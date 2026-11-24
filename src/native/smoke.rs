//! Interactive checks observe delivered window messages, not merely successful
//! SendInput calls. No normal instance mutex/event is opened in this mode.
use super::{Session, input};
use crate::{Direction, Key, Output, Platform};
use std::ptr::{null, null_mut};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint, ScreenToClient,
    },
    System::Threading::*,
    UI::{HiDpi::PhysicalToLogicalPointForPerMonitorDPI, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Seen {
    Key(u16, bool),
    Wheel(i16),
    Mouse(u16, bool),
}

pub(super) struct Capture {
    pub(super) lost: bool,
    pub(super) output_failed: bool,
    overflow: bool,
    seen: Vec<Seen>,
    source_keys: [bool; 256],
    output_keys: [bool; 256],
    source_mouse: [bool; 3],
    output_mouse: [bool; 5],
    source_async: [bool; 2],
    pub(super) keyboard_hooks: u32,
    pub(super) raw_rear_releases: u32,
    pub(super) rear_source_consumed: bool,
    pub(super) rejected_mouse_point: Option<(i32, i32)>,
}
impl Capture {
    pub(super) fn new() -> Self {
        Self {
            lost: false,
            output_failed: false,
            overflow: false,
            seen: Vec::with_capacity(1024),
            source_keys: [false; 256],
            output_keys: [false; 256],
            source_mouse: [false; 3],
            output_mouse: [false; 5],
            source_async: [VK_F13, VK_F14].map(|vk| unsafe { GetAsyncKeyState(vk as i32) } < 0),
            keyboard_hooks: 0,
            raw_rear_releases: 0,
            rear_source_consumed: false,
            rejected_mouse_point: None,
        }
    }
    pub(super) fn has_pending_input(&self) -> bool {
        self.source_keys
            .iter()
            .chain(self.output_keys.iter())
            .chain(self.source_mouse.iter())
            .chain(self.output_mouse.iter())
            .any(|held| *held)
    }
    pub(super) fn observe(&mut self, msg: u32, w: WPARAM, _l: LPARAM) {
        let event = match msg {
            WM_KEYDOWN | WM_SYSKEYDOWN => Some(Seen::Key(w as u16, true)),
            WM_KEYUP | WM_SYSKEYUP => Some(Seen::Key(w as u16, false)),
            WM_MOUSEWHEEL => Some(Seen::Wheel((w >> 16) as i16)),
            WM_XBUTTONDOWN | WM_XBUTTONUP => {
                Some(Seen::Mouse((w >> 16) as u16 + 3, msg == WM_XBUTTONDOWN))
            }
            WM_LBUTTONDOWN | WM_LBUTTONUP => Some(Seen::Mouse(0, msg == WM_LBUTTONDOWN)),
            WM_RBUTTONDOWN | WM_RBUTTONUP => Some(Seen::Mouse(1, msg == WM_RBUTTONDOWN)),
            WM_MBUTTONDOWN | WM_MBUTTONUP => Some(Seen::Mouse(2, msg == WM_MBUTTONDOWN)),
            _ => None,
        };
        if let Some(event) = event {
            if self.seen.len() == self.seen.capacity() {
                self.overflow = true;
            } else {
                self.seen.push(event);
            }
        }
    }
    pub(super) fn output_attempt(&mut self, output: &Output) {
        let vk = |key: Key| match key {
            Key::Space => VK_SPACE,
            Key::E => b'E' as u16,
            Key::R => b'R' as u16,
            Key::LeftCtrl => VK_LCONTROL,
            Key::B => b'B' as u16,
        };
        match output {
            Output::KeyDown(key) | Output::KeyTap(key) => {
                self.output_keys[vk(*key) as usize] = true
            }
            Output::Click(crate::MouseButton::Primary) => self.output_mouse[0] = true,
            Output::Click(crate::MouseButton::Secondary) => self.output_mouse[1] = true,
            Output::Click(crate::MouseButton::Back) => self.output_mouse[3] = true,
            Output::Click(crate::MouseButton::Forward) => self.output_mouse[4] = true,
            _ => {}
        }
    }
    pub(super) fn output_success(&mut self, output: &Output) {
        match output {
            Output::KeyUp(key) | Output::KeyTap(key) => {
                let vk = match key {
                    Key::Space => VK_SPACE,
                    Key::E => b'E' as u16,
                    Key::R => b'R' as u16,
                    Key::LeftCtrl => VK_LCONTROL,
                    Key::B => b'B' as u16,
                };
                self.output_keys[vk as usize] = false;
            }
            Output::Click(crate::MouseButton::Primary) => self.output_mouse[0] = false,
            Output::Click(crate::MouseButton::Secondary) => self.output_mouse[1] = false,
            Output::Click(crate::MouseButton::Back) => self.output_mouse[3] = false,
            Output::Click(crate::MouseButton::Forward) => self.output_mouse[4] = false,
            _ => {}
        }
    }
}
pub(super) fn is_input_message(msg: u32) -> bool {
    matches!(
        msg,
        WM_KEYDOWN
            | WM_KEYUP
            | WM_SYSKEYDOWN
            | WM_SYSKEYUP
            | WM_MOUSEWHEEL
            | WM_XBUTTONDOWN
            | WM_XBUTTONUP
            | WM_LBUTTONDOWN
            | WM_LBUTTONUP
            | WM_RBUTTONDOWN
            | WM_RBUTTONUP
            | WM_MBUTTONDOWN
            | WM_MBUTTONUP
    )
}
fn capture(session: &mut Session) -> &mut Capture {
    session.state.smoke.as_mut().expect("capture session")
}
fn contained(session: &mut Session) -> Result<(), String> {
    let foreground = unsafe { GetForegroundWindow() } == session.state.hwnd;
    let captured = unsafe { GetCapture() } == session.state.hwnd;
    if !foreground || !captured {
        capture(session).lost = true;
    }
    let c = capture(session);
    if c.lost {
        return Err(format!(
            "Native smoke containment lost; injection stopped (no releases sent outside capture); foreground={foreground}, capture={captured}, rejected_mouse_point={:?}",
            c.rejected_mouse_point
        ));
    }
    if c.output_failed {
        return Err("Native generated output failed or was only partially inserted".into());
    }
    if c.overflow {
        return Err("Native capture overflow; output cannot be verified".into());
    }
    if session.stopped() {
        return Err("Native smoke cancelled".into());
    }
    Ok(())
}
fn drive(session: &mut Session, milliseconds: u64) -> Result<(), String> {
    let deadline = input::now() + milliseconds;
    while input::now() < deadline {
        contained(session)?;
        session.turn()?;
        session.wait(deadline)?;
    }
    contained(session)
}
fn key(session: &mut Session, vk: u16, down: bool) -> Result<(), String> {
    contained(session)?;
    // Record before insertion, so even a partial failure has scoped cleanup.
    if down {
        capture(session).source_keys[vk as usize] = true;
    }
    input::send(
        &[input::keyboard(vk, down, input::TEST_MARKER)],
        Some(session.state.hwnd),
    )
    .map_err(|_| "Native test key insertion failed".to_string())?;
    if !down {
        capture(session).source_keys[vk as usize] = false;
    }
    Ok(())
}
fn button(session: &mut Session, index: usize, down: bool) -> Result<(), String> {
    contained(session)?;
    if !pointer_in_client(session.state.hwnd) {
        capture(session).lost = true;
        return Err("Mouse target left capture; no test click injected".into());
    }
    if down {
        capture(session).source_mouse[index] = true;
    }
    let flags = match (index, down) {
        (0, true) => MOUSEEVENTF_LEFTDOWN,
        (0, false) => MOUSEEVENTF_LEFTUP,
        (1, true) => MOUSEEVENTF_RIGHTDOWN,
        (1, false) => MOUSEEVENTF_RIGHTUP,
        (2, true) => MOUSEEVENTF_MIDDLEDOWN,
        _ => MOUSEEVENTF_MIDDLEUP,
    };
    input::send(
        &[input::mouse(flags, 0, input::TEST_MARKER)],
        Some(session.state.hwnd),
    )
    .map_err(|_| "Native test mouse insertion failed".to_string())?;
    if !down {
        capture(session).source_mouse[index] = false;
    }
    Ok(())
}
fn wheel(session: &mut Session, delta: i32) -> Result<(), String> {
    contained(session)?;
    if !pointer_in_client(session.state.hwnd) {
        capture(session).lost = true;
        return Err("Wheel target left capture; no test wheel injected".into());
    }
    input::send(
        &[input::mouse(
            MOUSEEVENTF_WHEEL,
            delta as u32,
            input::TEST_MARKER,
        )],
        Some(session.state.hwnd),
    )
    .map_err(|_| "Native test wheel insertion failed".to_string())
}
fn clear(session: &mut Session) {
    capture(session).seen.clear();
}
fn verify(
    session: &mut Session,
    name: &str,
    predicate: impl FnOnce(&[Seen]) -> bool,
) -> Result<(), String> {
    contained(session)?;
    if !predicate(&capture(session).seen) {
        let capture = capture(session);
        return Err(format!(
            "FAIL {name}: captured {:?}; keyboard_hooks={}, our_F13_source_consumed={}, raw_F13_releases={}",
            capture.seen, capture.keyboard_hooks, capture.rear_source_consumed, capture.raw_rear_releases
        ));
    }
    println!("PASS {name} (captured native messages)");
    Ok(())
}
fn no_keys(events: &[Seen], keys: &[u16]) -> bool {
    events
        .iter()
        .all(|event| !matches!(event, Seen::Key(vk, _) if keys.contains(vk)))
}
fn pairs(events: &[Seen], vk: u16) -> bool {
    let mut count = 0;
    for down in events.iter().filter_map(|event| match event {
        Seen::Key(key, down) if *key == vk => Some(*down),
        _ => None,
    }) {
        if down != (count % 2 == 0) {
            return false;
        }
        count += 1;
    }
    count >= 2 && count % 2 == 0
}
fn profile(session: &mut Session, game: bool) {
    if game {
        session.state.select_profile(Some("FSD-Win64-Shipping.exe"));
    } else {
        let process = input::foreground_process();
        session.state.select_profile(process.as_deref());
    }
}
pub(super) fn placement() -> (i32, i32, i32, i32) {
    let fallback = (CW_USEDEFAULT, CW_USEDEFAULT, 760, 420);
    unsafe {
        let mut point = POINT::default();
        if GetCursorPos(&mut point) == 0 {
            return fallback;
        }
        let monitor = MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if monitor.is_null() || GetMonitorInfoW(monitor, &mut info) == 0 {
            return fallback;
        }
        let work = info.rcWork;
        let width = 760.min(work.right - work.left);
        let height = 420.min(work.bottom - work.top);
        if width <= 0 || height <= 0 {
            return fallback;
        }
        (
            (point.x - width / 2).clamp(work.left, work.right - width),
            (point.y - height / 2).clamp(work.top, work.bottom - height),
            width,
            height,
        )
    }
}
fn point_in_client(hwnd: HWND, mut point: POINT) -> bool {
    unsafe {
        let mut rect = RECT::default();
        ScreenToClient(hwnd, &mut point) != 0
            && GetClientRect(hwnd, &mut rect) != 0
            && point.x >= rect.left
            && point.x < rect.right
            && point.y >= rect.top
            && point.y < rect.bottom
    }
}
pub(super) fn pointer_in_client(hwnd: HWND) -> bool {
    unsafe {
        let mut point = POINT::default();
        GetCursorPos(&mut point) != 0 && WindowFromPoint(point) == hwnd && point_in_client(hwnd, point)
    }
}
pub(super) fn physical_point_in_client(hwnd: HWND, mut point: POINT) -> bool {
    // MSLLHOOKSTRUCT uses physical/per-monitor-aware coordinates, whereas this
    // window's client APIs can be DPI-virtualized. Convert without an input query.
    (unsafe { PhysicalToLogicalPointForPerMonitorDPI(hwnd, &mut point) != 0 })
        && point_in_client(hwnd, point)
}
fn checks(session: &mut Session) -> Result<(), String> {
    profile(session, false);
    if pointer_in_client(session.state.hwnd) {
        clear(session);
        key(session, VK_F13, true)?;
        drive(session, 85)?;
        key(session, VK_F13, false)?;
        drive(session, 90)?;
        let source_reached_our_hook = capture(session).rear_source_consumed;
        verify(
            session,
            "desktop F13 suppression and held scrolling",
            |events| {
                source_reached_our_hook
                    && no_keys(events, &[VK_F13])
                    && events.contains(&Seen::Wheel(-120))
            },
        )?;
        clear(session);
        wheel(session, 30)?;
        drive(session, 60)?;
        verify(session, "idle partial wheel normalized", |events| {
            events == [Seen::Wheel(120)]
        })?;
        clear(session);
        for direction in [Direction::Up, Direction::Down] {
            session
                .state
                .adapter
                .emit(
                    Output::Wheel {
                        direction,
                        power: 8,
                    },
                    false,
                )
                .map_err(|_| "Could not queue native wheel boundary check".to_string())?;
            // Observe each sign before inserting its opposite; the assertion
            // is the delivered signed boundary, not an opposite-delta batch.
            drive(session, 60)?;
        }
        verify(session, "signed 16-bit wheel chunk boundary", |events| {
            events == [Seen::Wheel(30_720), Seen::Wheel(-30_720)]
        })?;
    } else {
        println!("SKIP desktop F13/wheel: pointer outside capture client (no wheel injected)");
    }
    if !pointer_in_client(session.state.hwnd) {
        println!("SKIP F15/F16 mouse clicks: pointer outside capture client");
    } else {
        clear(session);
        key(session, VK_F15, true)?;
        key(session, VK_F15, false)?;
        key(session, VK_F16, true)?;
        key(session, VK_F16, false)?;
        drive(session, 80)?;
        verify(
            session,
            "F15/F16 click pairs and source suppression",
            |events| {
                events
                    == [
                        Seen::Mouse(4, true),
                        Seen::Mouse(4, false),
                        Seen::Mouse(5, true),
                        Seen::Mouse(5, false),
                    ]
            },
        )?;
    }
    if pointer_in_client(session.state.hwnd) {
        clear(session);
        key(session, VK_LCONTROL, true)?;
        wheel(session, 30)?;
        key(session, VK_LCONTROL, false)?;
        drive(session, 60)?;
        verify(
            session,
            "Ctrl+partial-wheel passes through unchanged",
            |events| {
                events
                    .iter()
                    .filter(|event| matches!(event, Seen::Wheel(_)))
                    .copied()
                    .eq([Seen::Wheel(30)])
            },
        )?;
    } else {
        println!("SKIP Ctrl+wheel passthrough: pointer outside capture client");
    }

    profile(session, true);
    clear(session);
    key(session, VK_F13, true)?;
    drive(session, 80)?;
    key(session, VK_F13, false)?;
    drive(session, 65)?;
    verify(session, "forced game Space rapid taps", |events| {
        pairs(events, VK_SPACE) && no_keys(events, &[VK_F13])
    })?;
    clear(session);
    key(session, VK_F14, true)?;
    key(session, VK_F13, true)?;
    drive(session, 80)?;
    key(session, VK_F13, false)?;
    key(session, VK_F14, false)?;
    drive(session, 65)?;
    verify(session, "forced game forward/rear E chord", |events| {
        pairs(events, b'E' as u16) && no_keys(events, &[VK_F13, VK_F14, VK_SPACE])
    })?;
    if !pointer_in_client(session.state.hwnd) {
        println!("SKIP deposit/primary/axe mouse-source checks: pointer outside capture client");
    } else {
        clear(session);
        button(session, 2, true)?;
        drive(session, 15)?;
        button(session, 2, false)?;
        drive(session, 155)?;
        verify(
            session,
            "forced game deposit finishes released cycle",
            |events| {
                events
                    .iter()
                    .filter(|event| matches!(event, Seen::Key(_, _)))
                    .copied()
                    .eq([
                        Seen::Key(b'R' as u16, true),
                        Seen::Key(b'R' as u16, false),
                        Seen::Key(VK_CONTROL, true),
                        Seen::Key(VK_CONTROL, false),
                    ])
                    && !events
                        .iter()
                        .any(|event| matches!(event, Seen::Mouse(2, _)))
            },
        )?;
        clear(session);
        key(session, VK_F14, true)?;
        button(session, 0, true)?;
        drive(session, 80)?;
        button(session, 0, false)?;
        key(session, VK_F14, false)?;
        drive(session, 65)?;
        verify(session, "forced game primary rapid chord", |events| {
            let mut count = 0;
            for event in events
                .iter()
                .filter(|event| matches!(event, Seen::Mouse(0, _)))
            {
                if *event != Seen::Mouse(0, count % 2 == 0) {
                    return false;
                }
                count += 1;
            }
            count >= 2 && count % 2 == 0 && no_keys(events, &[VK_F14])
        })?;
        clear(session);
        key(session, VK_F14, true)?;
        button(session, 2, true)?;
        drive(session, 15)?;
        button(session, 2, false)?;
        key(session, VK_F14, false)?;
        drive(session, 410)?;
        verify(
            session,
            "forced game axe chord finishes released cycle",
            |events| {
                events
                    .iter()
                    .filter(|event| matches!(event, Seen::Key(_, _)))
                    .copied()
                    .eq([
                        Seen::Key(b'B' as u16, true),
                        Seen::Key(b'B' as u16, false),
                        Seen::Key(VK_CONTROL, true),
                        Seen::Key(VK_CONTROL, false),
                    ])
                    && !events
                        .iter()
                        .any(|event| matches!(event, Seen::Mouse(2, _)))
            },
        )?;
    }
    // Last check deliberately removes this capture's own keyboard hook. The
    // source up must then arrive through the independent raw observer instead.
    // Do not change a pre-existing historical async-down diagnostic.
    profile(session, false);
    if capture(session).source_async[0] {
        return Err("Cannot test raw F13 fallback without changing historical async state".into());
    }
    clear(session);
    key(session, VK_F13, true)?;
    drive(session, 85)?;
    let raw_before = capture(session).raw_rear_releases;
    let hook = std::mem::replace(&mut session.keyboard, null_mut());
    if hook.is_null() || unsafe { UnhookWindowsHookEx(hook) } == 0 {
        return Err("Removing owned keyboard hook for raw-release fallback failed".into());
    }
    key(session, VK_F13, false)?;
    drive(session, 100)?;
    let raw_break = capture(session).raw_rear_releases > raw_before;
    let released = session.state.adapter.tracker.held().is_some_and(|held| !held[0]);
    verify(session, "independent marked raw F13 break after owned hook removal", |events| {
        raw_break && released && events.contains(&Seen::Key(VK_F13, false))
    })?;
    clear(session);
    drive(session, 120)?;
    verify(session, "raw source release stops scrolling without mapped keyup", |events| {
        !events.iter().any(|event| matches!(event, Seen::Wheel(_)))
    })?;
    println!(
        "Coverage: real hooks, SendInput, delivered capture messages, output pairs and suppression. Game selection forced only inside capture; no claim of game binding effects, physical-device hold proof, secure-desktop behavior, replacement, or scheduling precision."
    );
    Ok(())
}
pub(super) fn cleanup(session: &mut Session) -> Result<(), String> {
    let hwnd = session.state.hwnd;
    if !capture(session).has_pending_input() {
        return Ok(());
    }
    if unsafe { GetForegroundWindow() } != hwnd || unsafe { GetCapture() } != hwnd {
        return Err("Cleanup: containment lost; no synthetic releases sent outside capture".into());
    }
    let mouse_safe = pointer_in_client(hwnd);
    let c = capture(session);
    let mouse_pending = c
        .source_mouse
        .iter()
        .chain(c.output_mouse.iter())
        .any(|held| *held);
    let mut inputs = [INPUT::default(); 32];
    let mut count = 0;
    for vk in 0..256 {
        // Never clear a reserved source's pre-existing async-down state. All
        // reserved source pairs in this smoke are mapped and suppressed.
        let existing_source = (vk == VK_F13 as usize && c.source_async[0])
            || (vk == VK_F14 as usize && c.source_async[1]);
        if (c.source_keys[vk] && !existing_source) || c.output_keys[vk] {
            if count == inputs.len() {
                break;
            }
            inputs[count] = input::keyboard(vk as u16, false, input::OWN_MARKER);
            count += 1;
        }
    }
    for (index, flags) in [
        MOUSEEVENTF_LEFTUP,
        MOUSEEVENTF_RIGHTUP,
        MOUSEEVENTF_MIDDLEUP,
    ]
    .into_iter()
    .enumerate()
    {
        if mouse_safe && (c.source_mouse[index] || c.output_mouse[index]) && count < inputs.len() {
            inputs[count] = input::mouse(flags, 0, input::OWN_MARKER);
            count += 1;
        }
    }
    for (index, data) in [(3, XBUTTON1), (4, XBUTTON2)] {
        if mouse_safe && c.output_mouse[index] && count < inputs.len() {
            inputs[count] = input::mouse(MOUSEEVENTF_XUP, data as u32, input::OWN_MARKER);
            count += 1;
        }
    }
    if count > 0 && input::send(&inputs[..count], Some(hwnd)).is_err() {
        return Err("Cleanup: scoped synthetic releases failed/partial".into());
    }
    if mouse_pending && !mouse_safe {
        return Err("Cleanup: pointer outside capture; owned mouse releases withheld".into());
    }
    Ok(())
}
struct EventHandle(HANDLE);
impl Drop for EventHandle {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}
pub(super) fn run() -> Result<(), String> {
    let previous = unsafe { GetForegroundWindow() };
    let exit = EventHandle(unsafe { CreateEventW(null(), 1, 0, null()) });
    if exit.0.is_null() {
        return Err(input::error("Creating isolated capture cancellation event"));
    }
    let mut session = Session::create(true, exit.0)?;
    let hwnd = session.state.hwnd;
    unsafe {
        ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
        SetFocus(hwnd);
    }
    if unsafe { GetForegroundWindow() } == hwnd {
        unsafe {
            SetCapture(hwnd);
        }
    }
    let mut result = (|| {
        if unsafe { GetForegroundWindow() } != hwnd {
            return Err("Capture could not acquire foreground; no synthetic input was sent".into());
        }
        if unsafe { GetCapture() } != hwnd {
            return Err(
                "Capture could not acquire mouse capture; no synthetic input was sent".into(),
            );
        }
        if session.state.adapter.tracker.held().is_none() {
            return Err("Physical input/desktop query unavailable; no smoke input sent".into());
        }
        if session.state.adapter.tracker.modifiers() != 0
            || session
                .state
                .adapter
                .tracker
                .held()
                .is_some_and(|h| h.into_iter().any(|held| held))
        {
            return Err(
                "Ordinary source-control/modifier state is active; no smoke input sent".into(),
            );
        }
        for vk in [
            VK_SPACE,
            b'E' as u16,
            b'R' as u16,
            b'B' as u16,
            VK_F15,
            VK_F16,
        ] {
            if unsafe { GetAsyncKeyState(vk as i32) } < 0 {
                return Err("A smoke output/test key is already held; no smoke input sent".into());
            }
        }
        println!(
            "Native smoke: isolated foreground capture; no pointer movement; existing remappers remain untouched. Foreign-hook interference causes failures, not fake passes."
        );
        let source_async = capture(&mut session).source_async;
        println!(
            "Reserved-source async-down diagnostics (not physical holds): F13={}, F14={}",
            source_async[0], source_async[1]
        );
        if !pointer_in_client(hwnd) {
            println!(
                "SKIP mouse-dependent native checks: pointer is outside capture; keyboard checks continue"
            );
        }
        drive(&mut session, 50)?;
        checks(&mut session)?;
        let after = [VK_F13, VK_F14].map(|vk| unsafe { GetAsyncKeyState(vk as i32) } < 0);
        if after != capture(&mut session).source_async {
            return Err(
                "Reserved-source async state changed during smoke; no state reset attempted".into(),
            );
        }
        println!("PASS reserved-source async state preserved (suppressed test pairs)");
        Ok(())
    })();
    if let Err(error) = cleanup(&mut session) {
        eprintln!("{error}");
        if result.is_ok() {
            result = Err(error);
        }
    }
    if unsafe { GetCapture() } == hwnd {
        unsafe {
            ReleaseCapture();
        }
    }
    if capture(&mut session).lost && result.is_ok() {
        result = Err("Native smoke lost containment".into());
    }
    let hooks_removed = match session.remove_hooks() {
        Ok(()) => true,
        Err(error) => {
            result = Err(error);
            false
        }
    };
    // Restore only while the capture still owns focus, with hooks already gone.
    if unsafe { GetForegroundWindow() } == hwnd && !previous.is_null() {
        unsafe {
            SetForegroundWindow(previous);
        }
    }
    drop(session);
    println!(
        "Native smoke cleanup: hooks_removed={hooks_removed}, capture window destroyed, no normal-instance replacement performed"
    );
    result
}

#[cfg(test)]
mod cleanup_tests {
    use super::*;
    #[test]
    fn cleanup_is_unneeded_until_own_synthetic_input_is_pending() {
        let mut capture = Capture::new();
        assert!(!capture.has_pending_input());
        capture.output_keys[VK_SPACE as usize] = true;
        assert!(capture.has_pending_input());
        capture.output_keys[VK_SPACE as usize] = false;
        capture.source_mouse[0] = true;
        assert!(capture.has_pending_input());
    }
}
