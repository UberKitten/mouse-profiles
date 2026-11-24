//! Native session adapter. Hooks only update observed input and enqueue bounded
//! effects; every SendInput/Shell call runs after the hook has returned.
mod batch;
mod input;
mod controller;
mod sender;
mod signal;
mod raw;
mod smoke;

use crate::{Control, Direction, Event, InputError, Output, Platform, Snapshot, engine::Engine};
use input::{Tracker, now, wide};
use std::{
    cell::Cell,
    mem::size_of,
    ptr::{null, null_mut},
    sync::{Arc, Mutex, atomic::{AtomicU64, Ordering}},
};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    System::{Console::*, LibraryLoader::*, StationsAndDesktops::*, Threading::*},
    UI::{
        HiDpi::{GetDpiForWindow, SystemParametersInfoForDpi},
        Input::KeyboardAndMouse::*,
        Shell::*,
        WindowsAndMessaging::*,
    },
};

const CLASS: &str = "MouseProfilesRust.Session.CleanRoom.v1";
const TRAY_MESSAGE: u32 = WM_APP + 41;
const EFFECT_CAPACITY: usize = 64;
const INSTANCE_MUTEX: &str = "Local\\MouseProfilesRust.CleanRoom.v1.Mutex";
const INSTANCE_EXIT: &str = "Local\\MouseProfilesRust.CleanRoom.v1.Exit";
thread_local! { static STATE: Cell<*mut State> = const { Cell::new(null_mut()) }; }
static CONSOLE: Mutex<(isize, isize)> = Mutex::new((0, 0));

struct Effect {
    output: Output,
    owner: Option<u64>,
    profile_epoch: u64,
    wheel_window: Option<Option<u64>>,
}
struct Adapter {
    tracker: Tracker,
    effects: [Option<Effect>; EFFECT_CAPACITY],
    read: usize,
    len: usize,
    tip: Option<[u16; 128]>,
    warning: bool,
    window: Option<u64>,
}
impl Adapter {
    fn new() -> Self {
        Self {
            tracker: Tracker::new(),
            effects: std::array::from_fn(|_| None),
            read: 0,
            len: 0,
            tip: None,
            warning: false,
            window: None,
        }
    }
    fn pop(&mut self) -> Option<Effect> {
        if self.len == 0 {
            return None;
        }
        let effect = self.effects[self.read].take();
        self.read = (self.read + 1) % EFFECT_CAPACITY;
        self.len -= 1;
        effect
    }
    fn attribute(&mut self, old_len: usize, owner: Option<u64>, profile_epoch: u64) {
        for offset in old_len..self.len {
            if let Some(effect) = &mut self.effects[(self.read + offset) % EFFECT_CAPACITY] {
                effect.owner = owner;
                effect.profile_epoch = profile_epoch;
            }
        }
    }
    fn discard_owner(&mut self, owner: Option<u64>) {
        if owner.is_none() {
            return;
        }
        let original = self.len;
        for _ in 0..original {
            if let Some(effect) = self.pop()
                && effect.owner != owner
            {
                self.effects[(self.read + self.len) % EFFECT_CAPACITY] = Some(effect);
                self.len += 1;
            }
        }
    }
}
impl Platform for Adapter {
    fn snapshot(&mut self) -> Snapshot {
        let hwnd = unsafe { GetForegroundWindow() };
        self.window = (!hwnd.is_null()).then_some(hwnd as usize as u64);
        Snapshot {
            held: self.tracker.held(),
            modifiers: self.tracker.modifiers(),
            window: self.window,
        }
    }
    fn emit(&mut self, output: Output, _preserve_modifiers: bool) -> Result<(), InputError> {
        if self.len == EFFECT_CAPACITY {
            return Err(InputError);
        }
        let wheel_window = matches!(output, Output::Wheel { .. }).then_some(self.window);
        self.effects[(self.read + self.len) % EFFECT_CAPACITY] = Some(Effect {
            output,
            owner: None,
            profile_epoch: 0,
            wheel_window,
        });
        self.len += 1;
        Ok(())
    }
    fn tooltip(&mut self, text: &str) {
        let mut tip = [0; 128];
        for (to, from) in tip.iter_mut().take(127).zip(text.encode_utf16()) {
            *to = from;
        }
        self.tip = Some(tip);
    }
    fn rate_warning(&mut self) {
        self.warning = true;
    }
}

#[derive(Clone, Copy)]
struct PendingEmission {
    sequence: u64,
    owner: Option<u64>,
    wheel_epoch: Option<u64>,
}
struct State {
    engine: Engine,
    adapter: Adapter,
    hwnd: HWND,
    raw_observer_pid: u32,
    raw_observer_hwnd: HWND,
    smoke: Option<smoke::Capture>,
    batch: Option<batch::Batch>,
    paint_font: HFONT,
    stopping: bool,
    profile_epoch: u64,
    emission_sequence: u64,
    pending: Option<PendingEmission>,
    permit: Arc<AtomicU64>,
}
impl State {
    fn event(&mut self, event: Event) -> bool {
        let before = self.adapter.len;
        let consumed = self.engine.handle(now(), event, &mut self.adapter);
        self.adapter.attribute(before, self.engine.emission_owner(), self.profile_epoch);
        self.cancel_pending();
        consumed
    }
    fn pump(&mut self) {
        let before = self.adapter.len;
        self.engine.pump(now(), &mut self.adapter);
        self.adapter.attribute(before, self.engine.emission_owner(), self.profile_epoch);
    }
    fn select_profile(&mut self, process: Option<&str>) {
        let before = self.engine.profile();
        self.engine.evaluate_profile(process, &mut self.adapter);
        if self.engine.profile() != before {
            self.profile_epoch = self.profile_epoch.wrapping_add(1);
        }
        self.cancel_pending();
    }
    fn emission_allowed(&self, pending: PendingEmission) -> bool {
        !self.stopping
            && pending.wheel_epoch.is_none_or(|epoch| epoch == self.profile_epoch)
            && self.engine.emission_allowed(pending.owner, self.adapter.tracker.held())
    }
    fn cancel_pending(&self) {
        if let Some(pending) = self.pending && !self.emission_allowed(pending) {
            let _ = self.permit.compare_exchange(pending.sequence, 0, Ordering::AcqRel, Ordering::Acquire);
        }
    }
    fn contained(&mut self, marker: usize) -> bool {
        if self.batch.as_ref().is_some_and(|batch| !batch.ready) {
            return true;
        }
        if let Some(capture) = &mut self.smoke
            && (unsafe { GetForegroundWindow() } != self.hwnd
                || unsafe { GetCapture() } != self.hwnd)
        {
            capture.lost = true;
            // Never leak a synthetic smoke control or generated output when
            // containment has already been lost at hook-dispatch time.
            return !input::own(marker) && !input::test_source(marker);
        }
        true
    }
}

// Dispatching sent/internal hook work must remain possible while an I/O worker
// is blocked. Never hold a mutable State reference across this function.
pub(super) fn dispatch_one() -> bool {
    let mut message = MSG::default();
    unsafe {
        if PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) == 0 {
            return false;
        }
        if message.message == WM_QUIT {
            STATE.with(|slot| {
                if !slot.get().is_null() { (*slot.get()).stopping = true; }
            });
        } else {
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    true
}

unsafe extern "system" fn keyboard_hook(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code >= 0 {
        let key = unsafe { &*(l as *const KBDLLHOOKSTRUCT) };
        let consumed = STATE.with(|slot| {
            let ptr = slot.get();
            if ptr.is_null() {
                return false;
            }
            let state = unsafe { &mut *ptr };
            if let Some(capture) = &mut state.smoke {
                capture.keyboard_hooks += 1;
            }
            if !state.contained(key.dwExtraInfo) {
                return true;
            }
            let own = input::own(key.dwExtraInfo);
            if own && state.batch.is_none() {
                return false;
            }
            let down = matches!(w as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
            let vk = input::specific_vk(
                key.vkCode as u16,
                key.scanCode as u16,
                key.flags & LLKHF_EXTENDED != 0,
            );
            if !own {
                state.adapter.tracker.key(vk, down, key.time);
            }
            if let Some(batch) = &mut state.batch {
                if !batch.ready
                    || unsafe { GetForegroundWindow() } != state.hwnd
                    || unsafe { GetCapture() } != state.hwnd
                {
                    return false;
                }
                let routing = batch.key_hook(
                    vk,
                    down,
                    key.flags,
                    key.time,
                    own,
                    state.adapter.tracker.modifiers(),
                );
                let consumed = match routing {
                    batch::Routing::Pass => false,
                    batch::Routing::Consume => true,
                    batch::Routing::Engine => input::control(vk)
                        .is_some_and(|control| state.event(Event::Button(control, down))),
                };
                if let Some(batch) = &mut state.batch {
                    batch.key_result(vk, down, consumed, own, key.time);
                }
                return consumed;
            }
            if own || state.smoke.as_ref().is_some_and(|capture| capture.lost) {
                return false;
            }
            let consumed =
                input::control(vk).is_some_and(|control| state.event(Event::Button(control, down)));
            if let Some(capture) = &mut state.smoke
                && vk == VK_F13
                && input::test_source(key.dwExtraInfo)
                && consumed
            {
                capture.rear_source_consumed = true;
            }
            consumed
        });
        if consumed {
            return 1;
        }
    }
    unsafe { CallNextHookEx(null_mut(), code, w, l) }
}
unsafe extern "system" fn mouse_hook(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code >= 0 {
        let mouse = unsafe { &*(l as *const MSLLHOOKSTRUCT) };
        let consumed = STATE.with(|slot| {
            let ptr = slot.get();
            if ptr.is_null() {
                return false;
            }
            let state = unsafe { &mut *ptr };
            if !state.contained(mouse.dwExtraInfo) {
                return true;
            }
            let own = input::own(mouse.dwExtraInfo);
            if state.smoke.is_some()
                && (own || input::test_source(mouse.dwExtraInfo))
                // Use the event's position, never query the input thread from
                // inside its synchronous low-level mouse callback.
                && !smoke::physical_point_in_client(state.hwnd, mouse.pt)
            {
                if let Some(capture) = &mut state.smoke {
                    capture.lost = true;
                    capture.rejected_mouse_point = Some((mouse.pt.x, mouse.pt.y));
                }
                return true;
            }
            if own && state.batch.is_none() {
                return false;
            }
            let event = match w as u32 {
                WM_LBUTTONDOWN => Some(Event::Button(Control::Primary, true)),
                WM_LBUTTONUP => Some(Event::Button(Control::Primary, false)),
                WM_RBUTTONDOWN => Some(Event::Button(Control::Secondary, true)),
                WM_RBUTTONUP => Some(Event::Button(Control::Secondary, false)),
                WM_MBUTTONDOWN => Some(Event::Button(Control::Middle, true)),
                WM_MBUTTONUP => Some(Event::Button(Control::Middle, false)),
                WM_MOUSEWHEEL => match (mouse.mouseData >> 16) as i16 {
                    0 => None,
                    delta => Some(Event::Wheel(if delta > 0 {
                        Direction::Up
                    } else {
                        Direction::Down
                    })),
                },
                _ => None,
            };
            if !own && let Some(Event::Button(control, down)) = event {
                state.adapter.tracker.button(control, down, mouse.time);
            }
            if let Some(batch) = &mut state.batch {
                if !batch.ready
                    || unsafe { GetForegroundWindow() } != state.hwnd
                    || unsafe { GetCapture() } != state.hwnd
                {
                    return false;
                }
                return match batch.mouse_hook(
                    w as u32,
                    mouse.mouseData,
                    mouse.flags,
                    mouse.time,
                    own,
                ) {
                    batch::Routing::Pass => false,
                    batch::Routing::Consume => true,
                    batch::Routing::Engine => event.is_some_and(|event| state.event(event)),
                };
            }
            if own || state.smoke.as_ref().is_some_and(|capture| capture.lost) {
                return false;
            }
            event.is_some_and(|event| state.event(event))
        });
        if consumed {
            return 1;
        }
    }
    unsafe { CallNextHookEx(null_mut(), code, w, l) }
}

unsafe fn paint_batch_frame(dc: HDC, mut rect: RECT, text: &str, font: HFONT) {
    unsafe {
        FillRect(dc, &rect, GetSysColorBrush(COLOR_WINDOW));
        SetBkColor(dc, GetSysColor(COLOR_WINDOW));
        SetTextColor(dc, GetSysColor(COLOR_WINDOWTEXT));
        let selected = SelectObject(
            dc,
            if font.is_null() {
                GetStockObject(DEFAULT_GUI_FONT)
            } else {
                font
            },
        );
        SetBkMode(dc, TRANSPARENT as i32);
        rect.left += 12;
        rect.top += 10;
        rect.right -= 12;
        rect.bottom -= 8;
        DrawTextA(
            dc,
            text.as_ptr(),
            text.len() as i32,
            &mut rect,
            DT_NOPREFIX | DT_WORDBREAK,
        );
        SelectObject(dc, selected);
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if matches!(msg, raw::READY | raw::KEY | raw::INVALIDATE) && STATE.with(|slot| {
        let ptr = slot.get();
        !ptr.is_null() && raw::receive(unsafe { &mut *ptr }, msg, w, l)
    }) {
        return 0;
    }
    if msg == WM_PAINT {
        let text = STATE.with(|slot| {
            if slot.get().is_null() {
                None
            } else {
                unsafe {
                    (*slot.get())
                        .batch
                        .as_ref()
                        .map(|batch| (batch.paint_text(), (*slot.get()).paint_font))
                }
            }
        });
        if let Some((text, font)) = text {
            unsafe {
                let mut paint = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut paint);
                if !dc.is_null() {
                    let mut rect = RECT::default();
                    GetClientRect(hwnd, &mut rect);
                    paint_batch_frame(dc, rect, &text, font);
                }
                EndPaint(hwnd, &paint);
            }
            return 0;
        }
    }
    if msg == WM_CLOSE {
        STATE.with(|slot| {
            if !slot.get().is_null() {
                unsafe {
                    (*slot.get()).stopping = true;
                }
            }
        });
        return 0;
    }
    if msg == WM_INPUT {
        STATE.with(|slot| {
            if !slot.get().is_null() {
                let state = unsafe { &mut *slot.get() };
                let observe = state.batch.as_ref().is_some_and(|batch| batch.ready)
                    && unsafe { GetForegroundWindow() } == hwnd
                    && unsafe { GetCapture() } == hwnd;
                let observation = unsafe { state.adapter.tracker.raw(l, observe) };
                if observe && let Some(batch) = &mut state.batch {
                    batch.raw(observation);
                }
            }
        });
        // DefWindowProc must perform foreground WM_INPUT cleanup.
    } else if msg == WM_INPUT_DEVICE_CHANGE && w as u32 == 2 {
        STATE.with(|slot| {
            if !slot.get().is_null() {
                unsafe {
                    (*slot.get()).adapter.tracker.invalidate();
                }
            }
        });
    } else if msg == TRAY_MESSAGE
        && matches!(l as u32, WM_RBUTTONUP | WM_CONTEXTMENU | WM_LBUTTONUP)
    {
        unsafe {
            tray_menu(hwnd);
        }
        return 0;
    }
    let captured = STATE.with(|slot| {
        if slot.get().is_null() {
            return false;
        }
        let state = unsafe { &mut *slot.get() };
        if let Some(batch) = &mut state.batch
            && batch.ready
            && unsafe { GetForegroundWindow() } == hwnd
            && unsafe { GetCapture() } == hwnd
        {
            batch.window(
                msg,
                w,
                l,
                input::own(unsafe { GetMessageExtraInfo() } as usize),
            );
        }
        if let Some(capture) = &mut state.smoke {
            if state.batch.is_none() {
                capture.observe(msg, w, l);
            }
            return smoke::is_input_message(msg);
        }
        false
    });
    if captured {
        return 0;
    }
    unsafe { DefWindowProcW(hwnd, msg, w, l) }
}
unsafe fn tray_menu(hwnd: HWND) {
    let menu = unsafe { CreatePopupMenu() };
    if menu.is_null() {
        return;
    }
    unsafe {
        AppendMenuW(menu, MF_STRING, 1, wide("Exit").as_ptr());
        let mut point = POINT::default();
        if GetCursorPos(&mut point) != 0 {
            SetForegroundWindow(hwnd);
            let command = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
                point.x,
                point.y,
                0,
                hwnd,
                null(),
            );
            if command == 1 {
                PostMessageW(hwnd, WM_CLOSE, 0, 0);
            }
            PostMessageW(hwnd, WM_NULL, 0, 0);
        }
        DestroyMenu(menu);
    }
}

struct Instance {
    mutex: HANDLE,
    exit: HANDLE,
}
impl Instance {
    fn acquire() -> Result<Self, String> {
        unsafe {
            let mutex = CreateMutexW(null(), 1, wide(INSTANCE_MUTEX).as_ptr());
            if mutex.is_null() {
                return Err(input::error(
                    "Opening session instance mutex (access/privilege boundary)",
                ));
            }
            let existing = GetLastError() == ERROR_ALREADY_EXISTS;
            let exit = CreateEventW(null(), 1, 0, wide(INSTANCE_EXIT).as_ptr());
            if exit.is_null() {
                CloseHandle(mutex);
                return Err(input::error(
                    "Opening session exit event (access/privilege boundary)",
                ));
            }
            let mut status = if existing {
                WaitForSingleObject(mutex, 0)
            } else {
                WAIT_OBJECT_0
            };
            if status == WAIT_TIMEOUT {
                if SetEvent(exit) == 0 {
                    CloseHandle(exit);
                    CloseHandle(mutex);
                    return Err(input::error("Requesting prior instance exit"));
                }
                status = WaitForSingleObject(mutex, 5000);
            }
            if status != WAIT_OBJECT_0 && status != WAIT_ABANDONED {
                CloseHandle(exit);
                CloseHandle(mutex);
                return Err("Prior same-session instance did not exit within 5 seconds; it may be inaccessible across a privilege boundary".into());
            }
            // A brand-new owner must not erase a replacement request made while
            // it was still initializing. Existing owners reset after takeover.
            if existing {
                ResetEvent(exit);
            }
            Ok(Self { mutex, exit })
        }
    }
}
impl Drop for Instance {
    fn drop(&mut self) {
        unsafe {
            ReleaseMutex(self.mutex);
            CloseHandle(self.exit);
            CloseHandle(self.mutex);
        }
    }
}

unsafe extern "system" fn console_handler(kind: u32) -> i32 {
    if !matches!(
        kind,
        CTRL_C_EVENT
            | CTRL_BREAK_EVENT
            | CTRL_CLOSE_EVENT
            | CTRL_LOGOFF_EVENT
            | CTRL_SHUTDOWN_EVENT
    ) {
        return 0;
    }
    let done = {
        let handles = CONSOLE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (exit, done) = (handles.0 as HANDLE, handles.1 as HANDLE);
        if exit.is_null() {
            return 0;
        }
        let mut duplicate = null_mut();
        unsafe {
            SetEvent(exit);
            if !done.is_null() {
                DuplicateHandle(
                    GetCurrentProcess(),
                    done,
                    GetCurrentProcess(),
                    &mut duplicate,
                    0,
                    0,
                    DUPLICATE_SAME_ACCESS,
                );
            }
        }
        duplicate
    };
    if !done.is_null() {
        unsafe {
            if matches!(
                kind,
                CTRL_CLOSE_EVENT | CTRL_LOGOFF_EVENT | CTRL_SHUTDOWN_EVENT
            ) {
                WaitForSingleObject(done, 4000);
            }
            CloseHandle(done);
        }
    }
    1
}

struct Session {
    state: Box<State>,
    keyboard: HHOOK,
    mouse: HHOOK,
    icon: bool,
    class: Vec<u16>,
    module: HINSTANCE,
    exit: HANDLE,
    done: HANDLE,
    console: bool,
    observer: Option<raw::Observer>,
    sender: Option<sender::InputSender>,
    controller: Option<controller::Controller>,
}

// Called only on the hook thread, between message dispatches. Every mailbox
// operation is nonblocking; workers never borrow Engine or input-tracker state.
fn poll_background(state: *mut State, controller: &Option<controller::Controller>, observer: &mut Option<raw::Observer>) -> Result<(), String> {
    if let Some(observer) = observer && let Err(error) = observer.check() {
        let state = unsafe { &mut *state };
        state.adapter.tracker.invalidate();
        state.stopping = true;
        state.cancel_pending();
        return Err(error);
    }
    if let Some(controller) = controller && let Some(snapshot) = controller.try_snapshot()? {
        let state = unsafe { &mut *state };
        state.adapter.tracker.set_accessible(snapshot.accessible);
        state.select_profile(snapshot.process.as_deref());
    }
    Ok(())
}
impl Session {
    fn prepare_batch_window(&mut self) -> Result<(), String> {
        unsafe {
            let dpi = GetDpiForWindow(self.state.hwnd);
            if dpi == 0 {
                return Err(input::error("Reading capture window DPI"));
            }
            let mut metrics = NONCLIENTMETRICSW {
                cbSize: size_of::<NONCLIENTMETRICSW>() as u32,
                ..Default::default()
            };
            if SystemParametersInfoForDpi(
                SPI_GETNONCLIENTMETRICS,
                metrics.cbSize,
                (&mut metrics as *mut NONCLIENTMETRICSW).cast(),
                0,
                dpi,
            ) == 0
            {
                return Err(input::error("Reading system capture font"));
            }
            let mut font = metrics.lfMessageFont;
            font.lfHeight = -((u64::from(dpi) * 12 / 72) as i32);
            font.lfWidth = 0;
            let handle = CreateFontIndirectW(&font);
            if handle.is_null() {
                return Err(input::error("Creating readable capture font"));
            }
            self.state.paint_font = handle;
            if SetWindowPos(
                self.state.hwnd,
                null_mut(),
                0,
                0,
                1000,
                680,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            ) == 0
            {
                return Err(input::error("Sizing physical capture text area"));
            }
            Ok(())
        }
    }

    fn create(smoke_mode: bool, exit: HANDLE) -> Result<Self, String> {
        unsafe {
            let module = GetModuleHandleW(null());
            let class = wide(if smoke_mode {
                "MouseProfilesRust.DisposableCapture.v1"
            } else {
                CLASS
            });
            let wc = WNDCLASSW {
                lpfnWndProc: Some(window_proc),
                hInstance: module,
                lpszClassName: class.as_ptr(),
                hCursor: LoadCursorW(null_mut(), IDC_ARROW),
                hbrBackground: (windows_sys::Win32::Graphics::Gdi::COLOR_WINDOW + 1) as _,
                ..Default::default()
            };
            if RegisterClassW(&wc) == 0 {
                return Err(input::error("Registering native window class"));
            }
            let style = if smoke_mode {
                WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX
            } else {
                0
            };
            let (x, y, width, height) = if smoke_mode {
                smoke::placement()
            } else {
                (CW_USEDEFAULT, CW_USEDEFAULT, 760, 420)
            };
            let hwnd = CreateWindowExW(
                0,
                class.as_ptr(),
                wide(if smoke_mode {
                    "Mouse profiles: disposable native capture (do not change focus)"
                } else {
                    "Mouse profiles"
                })
                .as_ptr(),
                style,
                x,
                y,
                width,
                height,
                null_mut(),
                null_mut(),
                module,
                null(),
            );
            if hwnd.is_null() {
                UnregisterClassW(class.as_ptr(), module);
                return Err(input::error("Creating native session window"));
            }
            input::initialize_markers();
            let mut adapter = Adapter::new();
            adapter.tracker.refresh_desktop();
            let process = input::foreground_process();
            let engine = Engine::new(now(), process.as_deref(), &mut adapter);
            let state = Box::new(State {
                engine,
                adapter,
                hwnd,
                raw_observer_pid: 0,
                raw_observer_hwnd: null_mut(),
                smoke: smoke_mode.then(smoke::Capture::new),
                batch: None,
                paint_font: null_mut(),
                stopping: false,
                profile_epoch: 0,
                emission_sequence: 0,
                pending: None,
                permit: Arc::new(AtomicU64::new(0)),
            });
            let mut session = Self {
                state,
                keyboard: null_mut(),
                mouse: null_mut(),
                icon: false,
                class,
                module,
                exit,
                done: null_mut(),
                console: false,
                observer: None,
                sender: None,
                controller: None,
            };
            STATE.with(|slot| slot.set(&mut *session.state));
            input::register_raw(hwnd)?;
            session.observer = Some(raw::Observer::start(&mut *session.state)?);
            session.sender = Some(sender::InputSender::start(
                session.state.adapter.tracker.desktop(), Arc::clone(&session.state.permit),
            )?);
            if !smoke_mode {
                session.controller = Some(controller::Controller::start(hwnd, session.state.adapter.tracker.desktop())?);
            }
            session.done = CreateEventW(null(), 1, 0, null());
            if session.done.is_null() {
                return Err(input::error("Creating cleanup signal"));
            }
            *CONSOLE
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) =
                (exit as isize, session.done as isize);
            if SetConsoleCtrlHandler(Some(console_handler), 1) == 0 {
                return Err(input::error("Installing console cleanup handler"));
            }
            session.console = true;
            if !smoke_mode {
                let mut data = session.icon_data();
                data.uFlags = NIF_ICON | NIF_MESSAGE;
                data.uCallbackMessage = TRAY_MESSAGE;
                data.hIcon = LoadIconW(null_mut(), IDI_APPLICATION);
                if Shell_NotifyIconW(NIM_ADD, &data) == 0 {
                    return Err(input::error("Creating tray icon"));
                }
                session.icon = true;
            }
            session.keyboard = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook), module, 0);
            if session.keyboard.is_null() {
                return Err(input::error("Installing keyboard hook"));
            }
            session.mouse = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook), module, 0);
            if session.mouse.is_null() {
                return Err(input::error("Installing mouse hook"));
            }
            Ok(session)
        }
    }
    fn icon_data(&self) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.state.hwnd,
            uID: 1,
            ..Default::default()
        }
    }
    fn remove_hooks(&mut self) -> Result<(), String> {
        let keyboard = std::mem::replace(&mut self.keyboard, null_mut());
        let mouse = std::mem::replace(&mut self.mouse, null_mut());
        let keyboard_ok = keyboard.is_null() || unsafe { UnhookWindowsHookEx(keyboard) } != 0;
        let mouse_ok = mouse.is_null() || unsafe { UnhookWindowsHookEx(mouse) } != 0;
        if keyboard_ok && mouse_ok {
            Ok(())
        } else {
            Err(input::error(
                "Removing native hooks (a timed-out hook may already be absent)",
            ))
        }
    }
    fn turn(&mut self) -> Result<(), String> {
        // Pump callbacks even while another thread is inside SendInput, Shell
        // or a foreground/desktop query. No mutable State borrow spans dispatch.
        dispatch_one();
        poll_background(&mut *self.state, &self.controller, &mut self.observer)?;
        // One transition per turn, only after earlier effects have drained.
        // A pump-generated wheel is sent in this same turn, after its snapshot.
        if self.state.adapter.len == 0
            && !self.stopped()
            && self
                .state
                .batch
                .as_ref()
                .is_none_or(|batch| batch.ready && batch.armed)
        {
            self.state.pump();
        }
        if let Some(effect) = self.state.adapter.pop() {
            let gate = self
                .state
                .batch
                .as_ref()
                .is_none_or(|batch| batch.ready && batch.armed);
            if let Some(batch) = &mut self.state.batch {
                batch.output(&effect.output, "REQUEST");
            }
            let containment = self.state.smoke.as_ref().map(|_| self.state.hwnd);
            let safe_capture = containment.is_none_or(|hwnd| unsafe { GetForegroundWindow() } == hwnd && unsafe { GetCapture() } == hwnd && self.state.smoke.as_ref().is_some_and(|capture| !capture.lost));
            let safe_mouse = safe_capture
                && (containment.is_none()
                    || !matches!(effect.output, Output::Wheel { .. } | Output::Click(_))
                    || smoke::pointer_in_client(self.state.hwnd));
            if !safe_mouse && let Some(capture) = &mut self.state.smoke {
                capture.lost = true;
            }
            self.state.emission_sequence = self.state.emission_sequence.wrapping_add(1).max(1);
            let pending = PendingEmission {
                sequence: self.state.emission_sequence,
                owner: effect.owner,
                wheel_epoch: effect.wheel_window.map(|_| effect.profile_epoch),
            };
            let allowed = self.state.emission_allowed(pending);
            let completion = if gate && safe_mouse && allowed {
                if let Some(capture) = &mut self.state.smoke {
                    capture.output_attempt(&effect.output);
                }
                self.state.pending = Some(pending);
                self.state.permit.store(pending.sequence, Ordering::Release);
                let state = &mut *self.state as *mut State;
                let controller = &self.controller;
                let observer = &mut self.observer;
                let exit = self.exit;
                let mut background_error = None;
                let result = self.sender.as_mut().expect("session input sender").emit(
                    &effect.output, containment,
                    sender::Fence { sequence: pending.sequence, wheel_window: effect.wheel_window },
                    || {
                        if unsafe { WaitForSingleObject(exit, 0) } == WAIT_OBJECT_0 {
                            unsafe { (*state).stopping = true; }
                        }
                        let dispatched = dispatch_one();
                        if background_error.is_none() && let Err(error) = poll_background(state, controller, observer) {
                            background_error = Some(error);
                            unsafe { (*state).stopping = true; }
                        }
                        unsafe { (*state).cancel_pending(); }
                        dispatched
                    },
                );
                self.state.pending = None;
                self.state.permit.store(0, Ordering::Release);
                let completion = result?;
                if let Some(error) = background_error { return Err(error); }
                completion
            } else {
                sender::Completion {
                    outcome: if allowed { sender::Outcome::Failed } else { sender::Outcome::Cancelled },
                    finished_at: now(), accessible: self.state.adapter.tracker.held().is_some(),
                }
            };
            self.state.adapter.tracker.set_accessible(completion.accessible);
            match completion.outcome {
                sender::Outcome::Inserted => {
                    if let Some(batch) = &mut self.state.batch { batch.output(&effect.output, "INSERTED"); }
                    self.state.engine.input_emitted(completion.finished_at, effect.owner);
                    if let Some(capture) = &mut self.state.smoke { capture.output_success(&effect.output); }
                }
                sender::Outcome::Failed | sender::Outcome::Cancelled => {
                    if let Some(batch) = &mut self.state.batch {
                        batch.output(&effect.output, if completion.outcome == sender::Outcome::Cancelled { "CANCELLED" } else if gate { "FAILED" } else { "BLOCKED" });
                    }
                    self.state.engine.input_failed(completion.finished_at, effect.owner);
                    self.state.adapter.discard_owner(effect.owner);
                    if completion.outcome == sender::Outcome::Failed && gate && let Some(capture) = &mut self.state.smoke {
                        capture.output_failed = true;
                    }
                }
            }
        }
        if let Some(controller) = &self.controller {
            if let Some(tip) = self.state.adapter.tip && controller.try_tooltip(tip)? {
                self.state.adapter.tip = None;
            }
            if self.state.adapter.warning && controller.try_warning()? {
                self.state.adapter.warning = false;
            }
        }
        Ok(())
    }
    fn wait(&self, deadline: u64) -> Result<(), String> {
        let due = self
            .state
            .engine
            .next_due()
            .unwrap_or(u64::MAX)
            .min(deadline);
        let timeout = if self.state.adapter.len > 0 {
            0
        } else {
            due.saturating_sub(now()).min(u32::MAX as u64 - 1) as u32
        };
        let result = unsafe {
            MsgWaitForMultipleObjectsEx(1, &self.exit, timeout, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
        };
        if result == WAIT_FAILED {
            return Err(input::error("Waiting for native input"));
        }
        Ok(())
    }
    fn stopped(&self) -> bool {
        self.state.stopping || unsafe { WaitForSingleObject(self.exit, 0) == WAIT_OBJECT_0 }
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        unsafe {
            if !self.keyboard.is_null() {
                UnhookWindowsHookEx(self.keyboard);
            }
            if !self.mouse.is_null() {
                UnhookWindowsHookEx(self.mouse);
            }
            self.state.permit.store(0, Ordering::Release);
            drop(self.sender.take());
            drop(self.controller.take());
            // No input hook remains while the owned observer is stopped/joined.
            drop(self.observer.take());
            STATE.with(|slot| slot.set(null_mut()));
            input::unregister_raw();
            if self.icon {
                Shell_NotifyIconW(NIM_DELETE, &self.icon_data());
            }
            DestroyWindow(self.state.hwnd);
            if !self.state.paint_font.is_null() {
                DeleteObject(self.state.paint_font);
            }
            UnregisterClassW(self.class.as_ptr(), self.module);
            if self.console {
                SetConsoleCtrlHandler(Some(console_handler), 0);
            }
            *CONSOLE
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = (0, 0);
            if !self.done.is_null() {
                SetEvent(self.done);
                CloseHandle(self.done);
            }
        }
    }
}

/// Run an ordinary, same-session, tray-controlled remapper; startup is untouched.
pub fn run() -> Result<(), String> {
    let instance = Instance::acquire()?;
    let mut session = Session::create(false, instance.exit)?;
    while !session.stopped() {
        session.turn()?;
        // Background controller posts a wake after each foreground/desktop
        // snapshot. This deadline also bounds exit/observer liveness polling.
        session.wait(now().saturating_add(500))?;
    }
    Ok(())
}

/// Inspect this initialized process only: no window, hook or input is created.
pub fn native_info() -> Result<(), String> {
    unsafe {
        let mut message = MSG::default();
        PeekMessageW(&mut message, null_mut(), 0, 0, PM_NOREMOVE);
        let executable = GetModuleHandleW(null());
        let mut callback_module = null_mut();
        if GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            keyboard_hook as *const () as *const u16,
            &mut callback_module,
        ) == 0
        {
            return Err(input::error("Resolving own hook callback module"));
        }
        let name = |handle| {
            input::user_object_name(handle)
                .map(|text| {
                    let end = text
                        .iter()
                        .position(|&value| value == 0)
                        .unwrap_or(text.len());
                    String::from_utf16_lossy(&text[..end])
                })
                .unwrap_or_else(|| "<unavailable>".into())
        };
        let station = name(GetProcessWindowStation());
        let desktop = name(GetThreadDesktop(GetCurrentThreadId()));
        let input = OpenInputDesktop(0, 0, DESKTOP_READOBJECTS);
        let input_name = name(input);
        if !input.is_null() {
            CloseDesktop(input);
        }
        println!(
            "Native hook contract: hook_id={WH_KEYBOARD_LL}, pointer_bytes={}, callback_module_matches_executable={}, thread_id={}, window_station={station}, thread_desktop={desktop}, input_desktop={input_name}",
            size_of::<usize>(),
            !executable.is_null() && executable == callback_module,
            GetCurrentThreadId()
        );
        if executable != callback_module
            || desktop == "<unavailable>"
            || input_name == "<unavailable>"
        {
            return Err("Own hook module/desktop contract could not be established".into());
        }
        Ok(())
    }
}

/// Isolated native verification; never acquires/replaces the normal instance.
pub fn native_smoke() -> Result<(), String> {
    smoke::run()
}

/// One bounded user-operated capture session; normal remapping stays inactive.
pub fn physical_batch() -> Result<(), String> {
    batch::run()
}

/// Internal observer process, never a remapper or input generator.
pub fn raw_observer(owner_pid: u32, owner_hwnd: usize) -> Result<(), String> {
    raw::run(owner_pid, owner_hwnd)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Key, MouseButton};

    #[test]
    fn deferred_queue_is_bounded_and_fifo() {
        let mut adapter = Adapter::new();
        for _ in 0..EFFECT_CAPACITY {
            adapter
                .emit(Output::Click(MouseButton::Back), false)
                .unwrap();
        }
        assert!(
            adapter
                .emit(Output::Click(MouseButton::Forward), false)
                .is_err()
        );
        for _ in 0..EFFECT_CAPACITY {
            assert_eq!(
                adapter.pop().unwrap().output,
                Output::Click(MouseButton::Back)
            );
        }
        assert!(adapter.pop().is_none());
    }

    #[test]
    fn deferred_failure_discards_only_its_generation() {
        let mut adapter = Adapter::new();
        adapter.emit(Output::KeyTap(Key::Space), true).unwrap();
        adapter.attribute(0, Some(11), 0);
        adapter.emit(Output::KeyTap(Key::E), true).unwrap();
        adapter.attribute(1, Some(12), 0);
        adapter
            .emit(Output::Click(MouseButton::Back), false)
            .unwrap();
        adapter.discard_owner(Some(11));
        adapter.discard_owner(None);
        assert_eq!(adapter.pop().unwrap().output, Output::KeyTap(Key::E));
        assert_eq!(
            adapter.pop().unwrap().output,
            Output::Click(MouseButton::Back)
        );
        assert!(adapter.pop().is_none());
    }

    #[test]
    fn deferred_profile_wheel_is_cancelled_but_started_game_cycle_finishes() {
        let mut adapter = Adapter::new();
        adapter.tracker.set_accessible(true);
        let engine = Engine::new(0, Some("editor.exe"), &mut adapter);
        let mut state = State {
            engine, adapter, hwnd: null_mut(), raw_observer_pid: 0,
            raw_observer_hwnd: null_mut(), smoke: None, batch: None,
            paint_font: null_mut(), stopping: false, profile_epoch: 0,
            emission_sequence: 7, pending: None, permit: Arc::new(AtomicU64::new(7)),
        };
        let wheel = PendingEmission { sequence: 7, owner: None, wheel_epoch: Some(0) };
        state.pending = Some(wheel);
        assert!(state.emission_allowed(wheel));
        state.select_profile(Some("FSD-Win64-Shipping.exe"));
        assert!(!state.emission_allowed(wheel));
        assert_eq!(state.permit.load(Ordering::Acquire), 0);
        state.pending = None;
        state.adapter.tracker.button(Control::Middle, true, 0);
        state.event(Event::Button(Control::Middle, true));
        let owner = state.engine.emission_owner().expect("started deposit");
        let cycle = PendingEmission { sequence: 8, owner: Some(owner), wheel_epoch: None };
        state.pending = Some(cycle);
        state.permit.store(8, Ordering::Release);
        state.adapter.tracker.button(Control::Middle, false, 1);
        state.event(Event::Button(Control::Middle, false));
        state.select_profile(Some("editor.exe"));
        assert!(state.emission_allowed(cycle));
        assert_eq!(state.permit.load(Ordering::Acquire), 8);
    }
}

#[cfg(test)]
mod paint_tests {
    use super::*;

    #[test]
    fn repaint_clears_previous_status_instead_of_accumulating_text() {
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            assert!(!dc.is_null());
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: 256,
                    biHeight: -64,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = null_mut();
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            assert!(!bitmap.is_null());
            let previous = SelectObject(dc, bitmap);
            let rect = RECT {
                left: 0,
                top: 0,
                right: 256,
                bottom: 64,
            };
            let color = GetSysColor(COLOR_WINDOW);
            let background = ((color & 0xff) << 16) | (color & 0xff00) | ((color >> 16) & 0xff);
            paint_batch_frame(dc, rect, "LONG OLD STATUS THAT MUST DISAPPEAR", null_mut());
            GdiFlush();
            let drew_text = std::slice::from_raw_parts(bits.cast::<u32>(), 256 * 64)
                .iter()
                .any(|pixel| pixel & 0x00ff_ffff != background);
            paint_batch_frame(dc, rect, "", null_mut());
            GdiFlush();
            let cleared = std::slice::from_raw_parts(bits.cast::<u32>(), 256 * 64)
                .iter()
                .all(|pixel| pixel & 0x00ff_ffff == background);
            SelectObject(dc, previous);
            DeleteObject(bitmap);
            DeleteDC(dc);
            assert!(drew_text);
            assert!(cleared, "new frame must erase every old status glyph");
        }
    }
}
