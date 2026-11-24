// Independent interactive normal --run regression. Operator preflight must first
// identify the unelevated Rust owner in the same account/logon/desktop session.
// This executable neither launches Rust nor selects/forces a Rust profile.
// Build (x64 Native Tools Command Prompt):
// cl /nologo /std:c++17 /EHsc /W4 /O2 tests\native_responsiveness.cpp /Fe:native_responsiveness.exe /link user32.lib gdi32.lib advapi32.lib
// Run: native_responsiveness.exe <exact-normal-Rust-owner-PID> [latency-ms=100]
#define WIN32_LEAN_AND_MEAN
#define NOMINMAX
#define UNICODE
#define _UNICODE
#ifndef _WIN32_WINNT
#define _WIN32_WINNT 0x0A00
#endif
#include <windows.h>
#include <atomic>
#include <algorithm>
#include <cstdint>
#include <cstdio>
#include <cwchar>
#include <cerrno>
#include <cstdlib>

#ifndef CREATE_WAITABLE_TIMER_HIGH_RESOLUTION
#define CREATE_WAITABLE_TIMER_HIGH_RESOLUTION 0x00000002
#endif

namespace {
constexpr wchar_t kRustClass[] = L"MouseProfilesRust.Session.CleanRoom.v1";
constexpr wchar_t kExitName[] = L"Local\\MouseProfilesRust.CleanRoom.v1.Exit";
constexpr wchar_t kCaptureClass[] = L"MouseProfilesRust.NormalResponsiveness.Capture.v1";
// Deliberately unrelated to both Rust low words 0x5431 and 0x5331.
constexpr ULONG_PTR kMoveTag = 0x6E725A21;
constexpr ULONG_PTR kWheelTag = 0x6E725A22;
constexpr ULONG_PTR kKeyTag = 0x6E725A23;
constexpr unsigned kPhases = 4;
constexpr ULONGLONG kOverallMs = 16000;
constexpr ULONGLONG kStallMs = 150;

enum Failure : unsigned {
    Ok, Arguments, Clock, Dpi, OwnerProcess, OwnerScope, OwnerWindow, ExitEvent,
    ReservedStateChanged, WindowSetup, Containment, HookSetup, TimerSetup, ThreadSetup,
    InsertFailed, CallbackAge, ChainLatency, MoveLatency, MoveStalled,
    OverallTimeout, SourceSuppression, MissingProgress, BadOutput,
    AdjustmentCount, NotAccelerated, ScrollAfterRelease, CleanupIncomplete,
    OwnerExited, TimerWait
};
const char* reason(unsigned code) {
    static const char* const names[] = {
        "ok", "arguments", "clock", "dpi_awareness", "owner_process", "owner_scope",
        "owner_normal_hidden_window", "owner_exit_event", "reserved_async_state_changed",
        "capture_window_setup", "containment_lost", "monitor_hook_setup",
        "high_resolution_timer_setup", "thread_setup", "sendinput_partial_or_failed",
        "callback_entry_age", "inclusive_hook_chain_latency", "window_move_latency",
        "move_progress_stalled", "overall_timeout", "original_source_not_suppressed",
        "missing_consumer_progress", "unexpected_output_delta", "adjustment_count",
        "acceleration_not_observed", "scroll_after_release_deadline", "cleanup_incomplete",
        "owner_exited", "timer_wait"
    };
    return code < sizeof(names) / sizeof(names[0]) ? names[code] : "unknown";
}
struct Phase {
    std::atomic<ULONGLONG> callbackCount{0}, callbackAgeUs{0}, chainUs{0};
    std::atomic<ULONGLONG> moves{0}, moveGapUs{0}, moveAgeUs{0};
    std::atomic<ULONGLONG> outputMessages{0}, outputDeltaAbs{0}, maxDelta{0};
    std::atomic<ULONGLONG> sourceMoves{0}, sourceWheels{0}, sourceKeys{0};
    std::atomic<ULONGLONG> sourceEvents{0}, insertFailures{0}, containmentLoss{0};
    std::atomic<ULONGLONG> originalWheels{0}, originalF13{0}, postRelease{0};
    std::atomic<ULONGLONG> startMs{0}, durationMs{0}, sourceEndMs{0};
    std::atomic<ULONGLONG> firstOutputMs{0}, lastOutputMs{0}, outputGapMs{0};
    std::atomic<ULONGLONG> ownHookWheels{0}, badHookWheels{0}, badWindowWheels{0};
    std::atomic<LONG> firstBadHookDelta{0}, firstBadWindowDelta{0};
};
struct App {
    DWORD ownerPid = 0, ownerThread = 0, uiThread = 0;
    DWORD rustTag = 0;
    HWND ownerWindow = nullptr, window = nullptr, priorForeground = nullptr;
    HANDLE owner = nullptr, rustExit = nullptr, stopEvent = nullptr;
    HANDLE emitter = nullptr, watchdog = nullptr, timer = nullptr;
    HHOOK hook = nullptr;
    RECT client{};
    int virtualX = 0, virtualY = 0, virtualWidth = 0, virtualHeight = 0;
    POINT savedPointer{}, center{};
    LONGLONG frequency = 0;
    ULONGLONG thresholdUs = 100000, beganMs = 0;
    std::atomic<unsigned> failure{Ok}, phase{0};
    std::atomic<bool> stop{false}, active{false}, finished{false}, f13Held{false};
    std::atomic<bool> cleanupHeld{false}, cleanupTimedOut{false};
    std::atomic<bool> exitAttempted{false}, exitSignaled{false}, captureReady{false};
    std::atomic<bool> containmentLost{false};
    bool reservedSampled = false, initialF13Async = false, finalF13Async = false;
    std::atomic<ULONGLONG> lastMoveQpc{0}, lastMoveMs{0};
    std::atomic<ULONGLONG> releaseMs{0}, adjustments{0};
    Phase stats[kPhases];
} g;

ULONGLONG qpc() {
    LARGE_INTEGER value{};
    QueryPerformanceCounter(&value);
    return static_cast<ULONGLONG>(value.QuadPart);
}
ULONGLONG microseconds(ULONGLONG ticks) {
    return ticks * 1000000ULL / static_cast<ULONGLONG>(g.frequency);
}
void maximum(std::atomic<ULONGLONG>& slot, ULONGLONG value) {
    auto old = slot.load(std::memory_order_relaxed);
    while (old < value && !slot.compare_exchange_weak(old, value, std::memory_order_relaxed)) {}
}
Phase& current() { return g.stats[g.phase.load(std::memory_order_relaxed)]; }
void fail(Failure code) {
    if (code == Containment) g.containmentLost.store(true);
    unsigned expected = Ok;
    g.failure.compare_exchange_strong(expected, code);
    g.stop.store(true);
    if (g.stopEvent) SetEvent(g.stopEvent);
}
bool inside(const RECT& rect, POINT p) {
    return p.x >= rect.left && p.x < rect.right && p.y >= rect.top && p.y < rect.bottom;
}
struct WindowsFound { DWORD pid; HWND window; DWORD thread; unsigned matching; unsigned other; };
BOOL CALLBACK findOwner(HWND hwnd, LPARAM data) {
    auto& found = *reinterpret_cast<WindowsFound*>(data);
    wchar_t name[96]{};
    if (GetClassNameW(hwnd, name, 96) && !wcscmp(name, kRustClass)) {
        DWORD pid = 0;
        DWORD thread = GetWindowThreadProcessId(hwnd, &pid);
        if (pid == found.pid && !IsWindowVisible(hwnd)) {
            ++found.matching;
            found.window = hwnd;
            found.thread = thread;
        } else {
            ++found.other;
        }
    }
    return TRUE;
}
bool verifiedOwner() {
    if (!g.owner || WaitForSingleObject(g.owner, 0) != WAIT_TIMEOUT) return false;
    WindowsFound found{g.ownerPid, nullptr, 0, 0, 0};
    if (!EnumWindows(findOwner, reinterpret_cast<LPARAM>(&found))) return false;
    return found.matching == 1 && found.other == 0 && found.window == g.ownerWindow &&
           found.thread == g.ownerThread;
}
// Only the retained original process + unique normal hidden window authorize
// signaling this session-local event. No process termination or replacement.
void requestRustExit() {
    if (g.exitAttempted.exchange(true)) return;
    if (g.rustExit && verifiedOwner()) g.exitSignaled.store(SetEvent(g.rustExit) != FALSE);
}
bool sameScope() {
    HANDLE ownToken = nullptr, rustToken = nullptr;
    if (!OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &ownToken)) return false;
    if (!OpenProcessToken(g.owner, TOKEN_QUERY, &rustToken)) {
        CloseHandle(ownToken);
        return false;
    }
    alignas(TOKEN_USER) BYTE ownUser[sizeof(TOKEN_USER) + SECURITY_MAX_SID_SIZE]{};
    alignas(TOKEN_USER) BYTE rustUser[sizeof(TOKEN_USER) + SECURITY_MAX_SID_SIZE]{};
    TOKEN_STATISTICS ownStats{}, rustStats{};
    TOKEN_ELEVATION ownElevation{}, rustElevation{};
    DWORD ownSession = 0, rustSession = 0, size = 0;
    bool match = GetTokenInformation(ownToken, TokenUser, ownUser, sizeof(ownUser), &size) &&
        GetTokenInformation(rustToken, TokenUser, rustUser, sizeof(rustUser), &size) &&
        EqualSid(reinterpret_cast<TOKEN_USER*>(ownUser)->User.Sid,
                 reinterpret_cast<TOKEN_USER*>(rustUser)->User.Sid) &&
        GetTokenInformation(ownToken, TokenStatistics, &ownStats, sizeof(ownStats), &size) &&
        GetTokenInformation(rustToken, TokenStatistics, &rustStats, sizeof(rustStats), &size) &&
        ownStats.AuthenticationId.LowPart == rustStats.AuthenticationId.LowPart &&
        ownStats.AuthenticationId.HighPart == rustStats.AuthenticationId.HighPart &&
        ProcessIdToSessionId(GetCurrentProcessId(), &ownSession) &&
        ProcessIdToSessionId(g.ownerPid, &rustSession) && ownSession == rustSession &&
        GetTokenInformation(ownToken, TokenElevation, &ownElevation, sizeof(ownElevation), &size) &&
        GetTokenInformation(rustToken, TokenElevation, &rustElevation, sizeof(rustElevation), &size) &&
        !ownElevation.TokenIsElevated && !rustElevation.TokenIsElevated;
    CloseHandle(rustToken);
    CloseHandle(ownToken);
    return match;
}

bool contained(POINT target, bool record = true) {
    GUITHREADINFO gui{sizeof(gui)};
    POINT pointer{};
    RECT rect{};
    POINT corners[2]{};
    bool safe = g.window && GetForegroundWindow() == g.window &&
        GetGUIThreadInfo(g.uiThread, &gui) && gui.hwndCapture == g.window &&
        GetPhysicalCursorPos(&pointer) && inside(g.client, pointer) &&
        WindowFromPoint(pointer) == g.window && inside(g.client, target) &&
        WindowFromPoint(target) == g.window && GetClientRect(g.window, &rect);
    if (safe) {
        corners[0] = {rect.left, rect.top};
        corners[1] = {rect.right, rect.bottom};
        // A zero MapWindowPoints return can also mean no displacement.
        SetLastError(ERROR_SUCCESS);
        int mapped = MapWindowPoints(g.window, nullptr, corners, 2);
        safe = (mapped != 0 || GetLastError() == ERROR_SUCCESS) &&
            corners[0].x == g.client.left && corners[0].y == g.client.top &&
            corners[1].x == g.client.right && corners[1].y == g.client.bottom;
    }
    if (!safe && record) {
        current().containmentLoss.fetch_add(1, std::memory_order_relaxed);
        fail(Containment);
    }
    return safe;
}

// Installed after Rust. This is an observer, never a consumer or input source.
// Only event point/time are read; no cursor, foreground, hit-test, Shell, or I/O
// queries occur on this synchronous callback path, including failure handling.
LRESULT CALLBACK mouseMonitor(int code, WPARAM message, LPARAM data) {
    const auto entered = qpc();
    bool measured = false;
    unsigned phase = g.phase.load(std::memory_order_relaxed);
    if (code == HC_ACTION && g.active.load(std::memory_order_relaxed)) {
        const auto& event = *reinterpret_cast<const MSLLHOOKSTRUCT*>(data);
        if (inside(g.client, event.pt)) {
            measured = true;
            auto& stats = g.stats[phase];
            if (message == WM_MOUSEWHEEL && static_cast<DWORD>(event.dwExtraInfo) == g.rustTag) {
                const int delta = static_cast<short>(HIWORD(event.mouseData));
                const auto magnitude = delta < 0 ? -delta : delta;
                stats.ownHookWheels.fetch_add(1, std::memory_order_relaxed);
                if ((delta >= 0 || magnitude % WHEEL_DELTA != 0) &&
                    stats.badHookWheels.fetch_add(1, std::memory_order_relaxed) == 0)
                    stats.firstBadHookDelta.store(delta, std::memory_order_relaxed);
            }
            const DWORD ageMs = GetTickCount() - event.time;
            const ULONGLONG ageUs = static_cast<ULONGLONG>(ageMs) * 1000;
            stats.callbackCount.fetch_add(1, std::memory_order_relaxed);
            maximum(stats.callbackAgeUs, ageUs);
            if (ageUs > g.thresholdUs) fail(CallbackAge);
        }
    }
    const LRESULT result = CallNextHookEx(nullptr, code, message, data);
    if (measured) {
        const auto elapsed = microseconds(qpc() - entered);
        maximum(g.stats[phase].chainUs, elapsed);
        if (elapsed > g.thresholdUs) fail(ChainLatency);
    }
    return result;
}

LRESULT CALLBACK windowProc(HWND hwnd, UINT message, WPARAM w, LPARAM l) {
    if (g.captureReady.load(std::memory_order_relaxed)) {
        auto& stats = current();
        const DWORD tag = static_cast<DWORD>(GetMessageExtraInfo());
        if (message == WM_MOUSEMOVE && tag == static_cast<DWORD>(kMoveTag)) {
            const auto now = qpc();
            const auto previous = g.lastMoveQpc.exchange(now);
            g.lastMoveMs.store(GetTickCount64());
            if (g.active.load(std::memory_order_relaxed)) {
                const auto gap = previous ? microseconds(now - previous) : 0;
                const ULONGLONG age = static_cast<ULONGLONG>(GetTickCount() -
                    static_cast<DWORD>(GetMessageTime())) * 1000;
                stats.moves.fetch_add(1, std::memory_order_relaxed);
                maximum(stats.moveGapUs, gap);
                maximum(stats.moveAgeUs, age);
                if (gap > g.thresholdUs || age > g.thresholdUs) fail(MoveLatency);
            }
        } else if (message == WM_MOUSEWHEEL) {
            if (tag == g.rustTag) {
                const int delta = GET_WHEEL_DELTA_WPARAM(w);
                const auto magnitude = static_cast<ULONGLONG>(delta < 0 ? -delta : delta);
                stats.outputMessages.fetch_add(1, std::memory_order_relaxed);
                const auto delivered = GetTickCount64();
                ULONGLONG unset = 0;
                stats.firstOutputMs.compare_exchange_strong(unset, delivered);
                const auto prior = stats.lastOutputMs.exchange(delivered);
                if (prior) maximum(stats.outputGapMs, delivered - prior);
                stats.outputDeltaAbs.fetch_add(magnitude, std::memory_order_relaxed);
                maximum(stats.maxDelta, magnitude);
                if (delta >= 0 || magnitude % WHEEL_DELTA != 0) {
                    if (stats.badWindowWheels.fetch_add(1) == 0) stats.firstBadWindowDelta.store(delta);
                    fail(BadOutput);
                }
                const auto release = g.releaseMs.load();
                if (release && GetTickCount64() > release + kStallMs) {
                    stats.postRelease.fetch_add(1, std::memory_order_relaxed);
                    fail(ScrollAfterRelease);
                }
            } else if (tag == static_cast<DWORD>(kWheelTag)) {
                stats.originalWheels.fetch_add(1, std::memory_order_relaxed);
                fail(SourceSuppression);
            }
            return 0;
        } else if ((message == WM_KEYDOWN || message == WM_KEYUP ||
                    message == WM_SYSKEYDOWN || message == WM_SYSKEYUP) && w == VK_F13) {
            stats.originalF13.fetch_add(1, std::memory_order_relaxed);
            fail(SourceSuppression);
            return 0;
        }
        if (message == WM_KILLFOCUS ||
            (message == WM_CAPTURECHANGED && reinterpret_cast<HWND>(l) != hwnd) ||
            (message == WM_ACTIVATEAPP && !w)) {
            stats.containmentLoss.fetch_add(1, std::memory_order_relaxed);
            fail(Containment);
        }
        if (message == WM_CLOSE) {
            fail(Containment);
            return 0;
        }
    }
    if (message == WM_PAINT) {
        PAINTSTRUCT paint{};
        HDC dc = BeginPaint(hwnd, &paint);
        RECT rect{};
        GetClientRect(hwnd, &rect);
        const wchar_t text[] = L"Normal Rust responsiveness regression\nDo not change focus or move the mouse.\nAutomatic capture: approximately 10 seconds.";
        DrawTextW(dc, text, -1, &rect, DT_CENTER | DT_VCENTER | DT_WORDBREAK);
        EndPaint(hwnd, &paint);
        return 0;
    }
    return DefWindowProcW(hwnd, message, w, l);
}

bool waitMs(unsigned ms, bool allowStop = false) {
    LARGE_INTEGER due{};
    due.QuadPart = -static_cast<LONGLONG>(ms) * 10000;
    if (!SetWaitableTimer(g.timer, &due, 0, nullptr, nullptr, FALSE)) {
        fail(TimerWait);
        return false;
    }
    if (allowStop) return WaitForSingleObject(g.timer, ms + 250) == WAIT_OBJECT_0;
    HANDLE handles[] = {g.stopEvent, g.timer};
    const DWORD result = WaitForMultipleObjects(2, handles, FALSE, ms + 250);
    if (result == WAIT_OBJECT_0 + 1) return !g.stop.load();
    if (result != WAIT_OBJECT_0) fail(TimerWait);
    return false;
}

bool insert(INPUT* inputs, UINT count, POINT target, bool cleanup = false) {
    if ((!cleanup && g.stop.load()) || !contained(target)) return false;
    auto& stats = current();
    const UINT sent = SendInput(count, inputs, sizeof(INPUT));
    stats.sourceEvents.fetch_add(sent, std::memory_order_relaxed);
    for (UINT i = 0; i < sent; ++i) {
        if (inputs[i].type == INPUT_KEYBOARD) stats.sourceKeys.fetch_add(1);
        else if (inputs[i].mi.dwFlags & MOUSEEVENTF_WHEEL) stats.sourceWheels.fetch_add(1);
        else stats.sourceMoves.fetch_add(1);
    }
    if (sent != count) {
        stats.insertFailures.fetch_add(1, std::memory_order_relaxed);
        fail(InsertFailed);
        return false;
    }
    return true;
}
INPUT keyInput(bool down) {
    INPUT input{};
    input.type = INPUT_KEYBOARD;
    input.ki.wVk = VK_F13;
    input.ki.dwFlags = down ? 0 : KEYEVENTF_KEYUP;
    input.ki.dwExtraInfo = kKeyTag;
    return input;
}
bool key(bool down, bool cleanup = false) {
    if (cleanup && !verifiedOwner()) return false;
    if (!contained(g.center)) return false;
    INPUT input = keyInput(down);
    if (down) {
        // Only the emitter performs releases, after SendInput reports insertion.
        g.releaseMs.store(0);
    } else {
        g.releaseMs.store(GetTickCount64());
    }
    const bool sent = insert(&input, 1, g.center, cleanup);
    if (sent) g.f13Held.store(down);
    return sent;
}
INPUT moveInput(POINT target) {
    INPUT input{};
    input.type = INPUT_MOUSE;
    const int x = g.virtualX, y = g.virtualY;
    const int width = g.virtualWidth, height = g.virtualHeight;
    // Pixel-center mapping, valid for negative virtual-desktop origins too.
    input.mi.dx = static_cast<LONG>((static_cast<LONGLONG>(target.x - x) * 65536 + 32768) / width);
    input.mi.dy = static_cast<LONG>((static_cast<LONGLONG>(target.y - y) * 65536 + 32768) / height);
    input.mi.dwFlags = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK;
    input.mi.dwExtraInfo = kMoveTag;
    return input;
}
bool batch(unsigned step, bool wheel) {
    // Ordinary coalescible movement, a tiny closed trajectory wholly inside the
    // owned client; neither clicks nor text nor other keys are generated.
    constexpr LONG dx[] = {-3, 0, 3, 3, 3, 0, -3, -3};
    constexpr LONG dy[] = {-3, -3, -3, 0, 3, 3, 3, 0};
    POINT target{g.center.x + dx[step % 8], g.center.y + dy[step % 8]};
    INPUT inputs[2]{};
    inputs[0] = moveInput(target);
    if (wheel) {
        inputs[1].type = INPUT_MOUSE;
        inputs[1].mi.dwFlags = MOUSEEVENTF_WHEEL;
        inputs[1].mi.mouseData = static_cast<DWORD>(-WHEEL_DELTA);
        inputs[1].mi.dwExtraInfo = kWheelTag;
    }
    return insert(inputs, wheel ? 2 : 1, target);
}
void startPhase(unsigned phase) {
    g.active.store(false);
    g.phase.store(phase);
    g.releaseMs.store(0);
    g.lastMoveQpc.store(qpc());
    g.lastMoveMs.store(GetTickCount64());
    g.stats[phase].startMs.store(GetTickCount64());
    g.active.store(true);
}
void endPhase() {
    g.active.store(false);
    auto& stats = current();
    if (!stats.sourceEndMs.load()) stats.sourceEndMs.store(GetTickCount64());
    stats.durationMs.store(GetTickCount64() - stats.startMs.load());
}
bool motion(unsigned durationMs, unsigned intervalMs, bool wheel) {
    const auto end = GetTickCount64() + durationMs;
    unsigned step = 0;
    while (!g.stop.load() && GetTickCount64() < end) {
        if (!batch(step++, wheel) || !waitMs(intervalMs)) return false;
    }
    return !g.stop.load();
}
bool releaseAndQuiet() {
    current().sourceEndMs.store(GetTickCount64());
    if (!key(false)) return false;
    // Continue move probes through the bounded drain and a 300 ms quiet interval.
    // No equality/order assumption is made about coalesced Windows messages.
    return motion(450, 8, false);
}
DWORD WINAPI emitterThread(void*) {
    // Allow the real normal session's foreground/profile poll to observe our
    // executable; this is not a forced-profile or Session.smoke entry point.
    if (waitMs(750) && contained(g.center)) {
        startPhase(0);
        bool good = motion(2000, 8, true);
        endPhase();
        if (good && waitMs(180)) {
            startPhase(1);
            good = motion(2000, 1, true);
            endPhase();
        }
        if (good && waitMs(180)) {
            startPhase(2);
            good = key(true) && motion(2000, 8, false) && releaseAndQuiet();
            endPhase();
        }
        if (good && !g.stop.load()) {
            startPhase(3);
            good = key(true);
            for (unsigned i = 0; good && i < 90; ++i) {
                good = batch(i, true);
                if (good) g.adjustments.fetch_add(1);
                if (good) good = waitMs(3);
            }
            if (good) good = motion(2000, 8, false) && releaseAndQuiet();
            endPhase();
        }
    }
    g.active.store(false);
    if (g.f13Held.load()) {
        // On abort, never chase another application with a synthetic key-up.
        if (contained(g.center, false)) key(false, true);
        if (g.f13Held.load()) {
            g.cleanupHeld.store(true);
            // Never leave the normal global owner running with a held source
            // when containment forbids our sole scoped key-up.
            requestRustExit();
        }
    }
    g.finished.store(true);
    return 0;
}
DWORD WINAPI watchdogThread(void*) {
    while (!g.finished.load()) {
        const auto now = GetTickCount64();
        if (g.active.load() && now - g.lastMoveMs.load() > kStallMs) {
            fail(MoveStalled);
            requestRustExit();
        }
        if (now - g.beganMs > kOverallMs) {
            fail(OverallTimeout);
            requestRustExit();
            return 0;
        }
        // Process-local wait only; no global timer resolution policy changes.
        Sleep(5);
    }
    return 0;
}

bool setup() {
    LARGE_INTEGER frequency{};
    if (!QueryPerformanceFrequency(&frequency) || frequency.QuadPart <= 0) {
        fail(Clock); return false;
    }
    g.frequency = frequency.QuadPart;
    if (!SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) &&
        !AreDpiAwarenessContextsEqual(GetThreadDpiAwarenessContext(),
                                      DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)) {
        fail(Dpi); return false;
    }
    g.virtualX = GetSystemMetrics(SM_XVIRTUALSCREEN);
    g.virtualY = GetSystemMetrics(SM_YVIRTUALSCREEN);
    g.virtualWidth = GetSystemMetrics(SM_CXVIRTUALSCREEN);
    g.virtualHeight = GetSystemMetrics(SM_CYVIRTUALSCREEN);
    if (g.virtualWidth <= 0 || g.virtualHeight <= 0) { fail(WindowSetup); return false; }
    g.owner = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, FALSE, g.ownerPid);
    if (!g.owner || g.ownerPid == GetCurrentProcessId()) { fail(OwnerProcess); return false; }
    if (!sameScope()) { fail(OwnerScope); return false; }
    WindowsFound found{g.ownerPid, nullptr, 0, 0, 0};
    if (!EnumWindows(findOwner, reinterpret_cast<LPARAM>(&found)) ||
        found.matching != 1 || found.other) { fail(OwnerWindow); return false; }
    g.ownerWindow = found.window;
    g.ownerThread = found.thread;
    if (!verifiedOwner()) { fail(OwnerWindow); return false; }
    g.rustExit = OpenEventW(EVENT_MODIFY_STATE | SYNCHRONIZE, FALSE, kExitName);
    if (!g.rustExit || WaitForSingleObject(g.rustExit, 0) != WAIT_TIMEOUT) {
        fail(ExitEvent); return false;
    }
    // A historical async high bit is not evidence of a physical reserved hold.
    // The normal hook must consume our fresh tagged pair without clearing it.
    g.initialF13Async = (GetAsyncKeyState(VK_F13) & 0x8000) != 0;
    g.reservedSampled = true;
    // Refuse modifiers rather than accidentally exercising a modified binding.
    if ((GetAsyncKeyState(VK_SHIFT) | GetAsyncKeyState(VK_CONTROL) |
         GetAsyncKeyState(VK_MENU) | GetAsyncKeyState(VK_LWIN) |
         GetAsyncKeyState(VK_RWIN)) & 0x8000) { fail(Containment); return false; }
    g.priorForeground = GetForegroundWindow();
    if (!GetPhysicalCursorPos(&g.savedPointer)) { fail(WindowSetup); return false; }
    MONITORINFO monitor{sizeof(monitor)};
    if (!GetMonitorInfoW(MonitorFromPoint(g.savedPointer, MONITOR_DEFAULTTONEAREST), &monitor) ||
        !inside(monitor.rcWork, g.savedPointer)) { fail(WindowSetup); return false; }
    const RECT work = monitor.rcWork;
    const LONG width = std::min<LONG>(600, work.right - work.left);
    const LONG height = std::min<LONG>(360, work.bottom - work.top);
    if (width < 100 || height < 100) { fail(WindowSetup); return false; }
    const LONG x = std::clamp(g.savedPointer.x - width / 2, work.left, work.right - width);
    const LONG y = std::clamp(g.savedPointer.y - height / 2, work.top, work.bottom - height);
    WNDCLASSEXW cls{sizeof(cls)};
    cls.lpfnWndProc = windowProc;
    cls.hInstance = GetModuleHandleW(nullptr);
    cls.lpszClassName = kCaptureClass;
    cls.hCursor = LoadCursorW(nullptr, IDC_ARROW);
    cls.hbrBackground = reinterpret_cast<HBRUSH>(COLOR_WINDOW + 1);
    if (!RegisterClassExW(&cls)) { fail(WindowSetup); return false; }
    g.window = CreateWindowExW(WS_EX_APPWINDOW, kCaptureClass,
        L"Rust normal-run responsiveness capture", WS_POPUP,
        x, y, width, height, nullptr, nullptr, cls.hInstance, nullptr);
    if (!g.window) { fail(WindowSetup); return false; }
    // Borderless client is already in physical coordinates under PMv2. Include
    // the saved point without injecting a setup click or moving outside capture.
    g.client = {x, y, x + width, y + height};
    g.center = {std::clamp(g.savedPointer.x, x + 8, x + width - 9),
                std::clamp(g.savedPointer.y, y + 8, y + height - 9)};
    ShowWindow(g.window, SW_SHOW);
    if (!SetForegroundWindow(g.window)) { fail(Containment); return false; }
    SetCapture(g.window);
    if (!contained(g.center)) return false;
    UpdateWindow(g.window);
    g.timer = CreateWaitableTimerExW(nullptr, nullptr, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                                    TIMER_MODIFY_STATE | SYNCHRONIZE);
    if (!g.timer) { fail(TimerSetup); return false; }
    g.hook = SetWindowsHookExW(WH_MOUSE_LL, mouseMonitor, GetModuleHandleW(nullptr), 0);
    if (!g.hook) { fail(HookSetup); return false; }
    g.captureReady.store(true);
    return true;
}
void pump() {
    while (!g.finished.load()) {
        // This thread never calls SendInput or joins a worker while hooks need
        // dispatch. Even while the emitter blocks, its message pump remains live.
        MSG message{};
        unsigned dispatched = 0;
        while (dispatched++ < 128 && PeekMessageW(&message, nullptr, 0, 0, PM_REMOVE)) {
            if (message.message == WM_QUIT) fail(Containment);
            else { TranslateMessage(&message); DispatchMessageW(&message); }
        }
        if (g.owner && WaitForSingleObject(g.owner, 0) == WAIT_OBJECT_0 && !g.stop.load())
            fail(OwnerExited);
        if (GetTickCount64() - g.beganMs > kOverallMs + 2000) {
            fail(CleanupIncomplete);
            g.cleanupTimedOut.store(true);
            break;
        }
        MsgWaitForMultipleObjectsEx(0, nullptr, 5, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
    }
}
void validate() {
    if (g.failure.load() != Ok) return;
    for (unsigned i = 0; i < kPhases; ++i) {
        const auto& stats = g.stats[i];
        if (!stats.durationMs.load() || !stats.callbackCount.load() ||
            !stats.moves.load() || !stats.outputMessages.load()) { fail(MissingProgress); return; }
        if (!stats.sourceEndMs.load() || !stats.firstOutputMs.load() ||
            stats.firstOutputMs.load() > stats.startMs.load() + 250 ||
            stats.lastOutputMs.load() + 250 < stats.sourceEndMs.load() ||
            stats.outputGapMs.load() > 250) { fail(MissingProgress); return; }
        if (stats.originalWheels.load() || stats.originalF13.load()) { fail(SourceSuppression); return; }
        if (stats.callbackAgeUs.load() > g.thresholdUs || stats.chainUs.load() > g.thresholdUs ||
            stats.moveGapUs.load() > g.thresholdUs || stats.moveAgeUs.load() > g.thresholdUs) {
            fail(MoveLatency); return;
        }
    }
    if (g.adjustments.load() != 90) fail(AdjustmentCount);
    if (g.stats[3].maxDelta.load() <= WHEEL_DELTA) fail(NotAccelerated);
    if (g.f13Held.load() || g.cleanupHeld.load() || g.cleanupTimedOut.load()) fail(CleanupIncomplete);
}
void closeHandle(HANDLE& handle) {
    if (handle) { CloseHandle(handle); handle = nullptr; }
}
void cleanup() {
    g.stop.store(true);
    if (g.stopEvent) SetEvent(g.stopEvent);
    g.captureReady.store(false);
    if (g.hook) { UnhookWindowsHookEx(g.hook); g.hook = nullptr; }
    // The emitter normally has already performed the sole scoped F13 release.
    // Never inject from the UI thread or release another application's capture.
    const bool ours = g.window && GetForegroundWindow() == g.window && GetCapture() == g.window;
    if (ours && !g.containmentLost.load() && inside(g.client, g.savedPointer) &&
        !SetPhysicalCursorPos(g.savedPointer.x, g.savedPointer.y)) fail(CleanupIncomplete);
    if (g.window && GetCapture() == g.window) ReleaseCapture();
    if (ours && !g.containmentLost.load() && GetForegroundWindow() == g.window &&
        g.priorForeground && IsWindow(g.priorForeground) &&
        !SetForegroundWindow(g.priorForeground)) fail(CleanupIncomplete);
    if (g.window) DestroyWindow(g.window);
    UnregisterClassW(kCaptureClass, GetModuleHandleW(nullptr));
    // A blocked emitter is not killed or allowed to touch destroyed resources:
    // on exceptional timeout keep its shared handles alive until process return.
    // Global storage remains valid, stop is sticky, and there are no more batches.
    if (!g.cleanupTimedOut.load()) {
        const bool emitterDone = !g.emitter || WaitForSingleObject(g.emitter, 100) == WAIT_OBJECT_0;
        const bool watchdogDone = !g.watchdog || WaitForSingleObject(g.watchdog, 100) == WAIT_OBJECT_0;
        if (!emitterDone || !watchdogDone) {
            g.cleanupTimedOut.store(true);
            fail(CleanupIncomplete);
        }
    }
    if (!g.cleanupTimedOut.load()) {
        if (g.timer) CancelWaitableTimer(g.timer);
        closeHandle(g.timer);
        closeHandle(g.stopEvent);
        closeHandle(g.rustExit);
        closeHandle(g.owner);
    }
    closeHandle(g.emitter);
    closeHandle(g.watchdog);
    if (g.reservedSampled) {
        g.finalF13Async = (GetAsyncKeyState(VK_F13) & 0x8000) != 0;
        if (g.finalF13Async != g.initialF13Async) fail(ReservedStateChanged);
    }
}
void report() {
    ULONGLONG worstAge = 0, worstChain = 0, worstGap = 0;
    for (const auto& stats : g.stats) {
        worstAge = std::max(worstAge, stats.callbackAgeUs.load());
        worstChain = std::max(worstChain, stats.chainUs.load());
        worstGap = std::max(worstGap, stats.moveGapUs.load());
    }
    std::printf("{\"ok\":%s,\"failure\":\"%s\",\"owner_pid\":%lu,\"threshold_us\":%llu,"
        "\"worst_callback_age_us\":%llu,\"worst_inclusive_chain_us\":%llu,\"worst_move_gap_us\":%llu,"
        "\"watchdog_exit_attempted\":%s,\"watchdog_exit_signaled\":%s,\"f13_release_withheld\":%s,"
        "\"cleanup_timed_out\":%s,\"adjustments\":%llu,"
        "\"reserved_async_sampled\":%s,\"initial_f13_async\":%s,\"final_f13_async\":%s,\"phases\":[",
        g.failure.load() == Ok ? "true" : "false", reason(g.failure.load()), g.ownerPid,
        g.thresholdUs, worstAge, worstChain, worstGap,
        g.exitAttempted.load() ? "true" : "false", g.exitSignaled.load() ? "true" : "false",
        g.cleanupHeld.load() ? "true" : "false", g.cleanupTimedOut.load() ? "true" : "false",
        g.adjustments.load(), g.reservedSampled ? "true" : "false",
        g.initialF13Async ? "true" : "false", g.finalF13Async ? "true" : "false");
    const char* const names[] = {"idle_125hz", "idle_1ms", "held", "accelerated_held"};
    for (unsigned i = 0; i < kPhases; ++i) {
        const auto& s = g.stats[i];
        const auto duration = s.durationMs.load();
        const double rate = duration ? s.sourceWheels.load() * 1000.0 / duration : 0;
        std::printf("%s{\"name\":\"%s\",\"duration_ms\":%llu,\"source_events\":%llu,"
            "\"source_moves\":%llu,\"source_wheels\":%llu,\"source_keys\":%llu,"
            "\"wheel_activations_per_second\":%.2f,\"over_500_activations_per_second\":%s,"
            "\"insert_failures\":%llu,\"containment_losses\":%llu,\"callbacks\":%llu,"
            "\"callback_age_us\":%llu,\"inclusive_chain_us\":%llu,\"window_moves\":%llu,"
            "\"move_gap_us\":%llu,\"move_age_us\":%llu,\"own_output_messages\":%llu,"
            "\"own_output_delta_abs\":%llu,\"max_output_delta\":%llu,"
            "\"output_progress_gap_ms\":%llu,"
            "\"own_hook_wheels\":%llu,\"bad_hook_wheels\":%llu,\"first_bad_hook_delta\":%ld,"
            "\"bad_window_wheels\":%llu,\"first_bad_window_delta\":%ld,"
            "\"original_wheels\":%llu,\"original_f13\":%llu,\"post_release_outputs\":%llu}",
            i ? "," : "", names[i], duration, s.sourceEvents.load(), s.sourceMoves.load(),
            s.sourceWheels.load(), s.sourceKeys.load(), rate, rate > 500 ? "true" : "false",
            s.insertFailures.load(), s.containmentLoss.load(), s.callbackCount.load(),
            s.callbackAgeUs.load(), s.chainUs.load(), s.moves.load(), s.moveGapUs.load(),
            s.moveAgeUs.load(), s.outputMessages.load(), s.outputDeltaAbs.load(), s.maxDelta.load(),
            s.outputGapMs.load(),
            s.ownHookWheels.load(), s.badHookWheels.load(), s.firstBadHookDelta.load(),
            s.badWindowWheels.load(), s.firstBadWindowDelta.load(),
            s.originalWheels.load(), s.originalF13.load(), s.postRelease.load());
    }
    std::puts("]}");
}
bool number(const wchar_t* text, unsigned long& value) {
    if (!text || !*text || *text == L'-' || *text == L'+') return false;
    wchar_t* end = nullptr;
    errno = 0;
    value = wcstoul(text, &end, 10);
    return !errno && end != text && !*end && value != 0;
}
} // namespace

int wmain(int argc, wchar_t** argv) {
    unsigned long pid = 0, threshold = 100;
    if ((argc != 2 && argc != 3) || !number(argv[1], pid) ||
        (argc == 3 && !number(argv[2], threshold))) {
        fail(Arguments);
        report();
        return 2;
    }
    g.ownerPid = pid;
    g.rustTag = 0x4f555431u ^ (g.ownerPid << 16);
    g.thresholdUs = static_cast<ULONGLONG>(threshold) * 1000;
    g.uiThread = GetCurrentThreadId();
    g.beganMs = GetTickCount64();
    g.stopEvent = CreateEventW(nullptr, TRUE, FALSE, nullptr);
    if (!g.stopEvent) fail(ThreadSetup);
    if (g.stopEvent && setup()) {
        g.watchdog = CreateThread(nullptr, 0, watchdogThread, nullptr, 0, nullptr);
        if (g.watchdog) g.emitter = CreateThread(nullptr, 0, emitterThread, nullptr, 0, nullptr);
        if (!g.watchdog || !g.emitter) {
            fail(ThreadSetup);
            g.finished.store(true);
        } else {
            pump();
        }
    } else {
        g.finished.store(true);
    }
    validate();
    cleanup();
    report();
    return g.failure.load() == Ok ? 0 : 1;
}
