//! One owned, bounded physical-input capture. Hook entry points only mutate
//! preallocated records; all UI, output flushing and arming service run later.
use super::{Session, input, smoke};
use crate::Output;
use std::{
    io::{self, Write},
    ptr::null,
    sync::Arc,
    time::Instant,
};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::{InvalidateRect, UpdateWindow},
    System::Threading::*,
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

const RECORD_CAPACITY: usize = 8192;
const CHECKLIST: &str = "1. Tap REAR once; wait for interception status.\n    Then hold REAR and FRONT about 1 second each.\n2. Tilt LEFT, then RIGHT.\n3. Wheel UP/DOWN; LEFT/RIGHT/MIDDLE click.\n4. Hold Ctrl: wheel both ways + tap REAR; release Ctrl.\n5. Optional F9: capture-only GAME; release between actions:\n    rear; front+rear; front+left/right. GAME middle stays passive.\n6. Release all, wait 1 second; Enter finishes / Esc cancels.\nKeep focus/pointer inside. Enter/Esc/close ends. No in-game test.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Routing {
    Pass,
    Consume,
    Engine,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Finish {
    Enter,
    Escape,
    Close,
}

#[derive(Debug)]
enum Kind {
    Key { vk: u16, down: bool },
    Mouse { message: u32, data: i32 },
    Output { output: Output, stage: &'static str },
    Notice(&'static str),
}

#[derive(Debug)]
struct Record {
    receipt_ms: u64,
    source_time: Option<u32>,
    path: &'static str,
    own_generated: bool,
    injected: Option<bool>,
    device_present: Option<bool>,
    flags: u32,
    kind: Kind,
}

#[derive(Default)]
struct Counts {
    key_hook: u64,
    mouse_hook: u64,
    raw: u64,
    window: u64,
    physical_source_hook: u64,
    generated_window: u64,
    requests: u64,
    inserted: u64,
    failed: u64,
    blocked: u64,
    original_f13_window: u64,
    raw_errors: u64,
    dropped: u64,
}

pub(super) struct Batch {
    pub(super) ready: bool,
    pub(super) armed: bool,
    start: Instant,
    records: Vec<Record>,
    counts: Counts,
    probe_down: bool,
    proof_pending: Option<u64>,
    probe_pair: bool,
    ever_armed: bool,
    // Observed non-injected hook transitions, not asynchronous key-state proof.
    held: [bool; 4],
    hook_seen: u16,
    raw_seen: u16,
    window_seen: u16,
    expected_f13_window: [u32; 2],
    finish: Option<Finish>,
    profile_request: bool,
    game: bool,
    profile_note: &'static str,
    paint: Arc<str>,
}

fn recognized_key(vk: u16) -> bool {
    matches!(
        vk,
        VK_F13
            | VK_F14
            | VK_F15
            | VK_F16
            | VK_F9
            | VK_RETURN
            | VK_ESCAPE
            | VK_CONTROL
            | VK_LCONTROL
            | VK_RCONTROL
            | VK_SHIFT
            | VK_LSHIFT
            | VK_RSHIFT
            | VK_MENU
            | VK_LMENU
            | VK_RMENU
            | VK_LWIN
            | VK_RWIN
            | VK_SPACE
    ) || matches!(vk, 0x42 | 0x45 | 0x52)
}

fn source_key(vk: u16) -> u16 {
    match vk {
        VK_F13 => 1,
        VK_F14 => 2,
        VK_F15 => 4,
        VK_F16 => 8,
        VK_CONTROL | VK_LCONTROL | VK_RCONTROL => 1 << 9,
        _ => 0,
    }
}

fn mouse_bits(msg: u32, data: i32) -> u16 {
    match msg {
        WM_MOUSEWHEEL if data > 0 => 1 << 4,
        WM_MOUSEWHEEL if data < 0 => 1 << 5,
        WM_LBUTTONDOWN => 1 << 6,
        WM_RBUTTONDOWN => 1 << 7,
        WM_MBUTTONDOWN => 1 << 8,
        _ => 0,
    }
}

fn recognized_mouse(msg: u32) -> bool {
    matches!(
        msg,
        WM_LBUTTONDOWN
            | WM_LBUTTONUP
            | WM_RBUTTONDOWN
            | WM_RBUTTONUP
            | WM_MBUTTONDOWN
            | WM_MBUTTONUP
            | WM_XBUTTONDOWN
            | WM_XBUTTONUP
            | WM_MOUSEWHEEL
            | WM_MOUSEHWHEEL
    )
}

impl Batch {
    pub(super) fn new() -> Self {
        let mut batch = Self {
            ready: false,
            armed: false,
            start: Instant::now(),
            records: Vec::with_capacity(RECORD_CAPACITY),
            counts: Counts::default(),
            probe_down: false,
            proof_pending: None,
            probe_pair: false,
            ever_armed: false,
            held: [false; 4],
            hook_seen: 0,
            raw_seen: 0,
            window_seen: 0,
            expected_f13_window: [0; 2],
            finish: None,
            profile_request: false,
            game: false,
            profile_note: "F9 requests a capture-local mode change only while idle.",
            paint: Arc::from(""),
        };
        batch.refresh_text();
        batch
    }

    fn elapsed(&self) -> u64 {
        self.start.elapsed().as_millis().min(u64::MAX as u128) as u64
    }

    fn record(&mut self, mut record: Record) {
        record.receipt_ms = self.elapsed();
        if self.records.len() < RECORD_CAPACITY {
            self.records.push(record);
        } else {
            self.counts.dropped += 1;
            // Incomplete evidence must never qualify a diagnostic as armed.
            self.armed = false;
        }
    }

    fn notice(&mut self, text: &'static str) {
        self.record(Record {
            receipt_ms: 0,
            source_time: None,
            path: "SERVICE",
            own_generated: false,
            injected: None,
            device_present: None,
            flags: 0,
            kind: Kind::Notice(text),
        });
    }

    pub(super) fn key_hook(
        &mut self,
        vk: u16,
        down: bool,
        flags: u32,
        time: u32,
        own: bool,
        modifiers: u8,
    ) -> Routing {
        if !self.ready || !recognized_key(vk) {
            return Routing::Pass;
        }
        let injected = flags & (LLKHF_INJECTED | LLKHF_LOWER_IL_INJECTED) != 0;
        self.counts.key_hook += 1;
        self.record(Record {
            receipt_ms: 0,
            source_time: Some(time),
            path: "LL_KEY",
            own_generated: own,
            injected: Some(injected),
            device_present: None,
            flags,
            kind: Kind::Key { vk, down },
        });
        if own || injected || self.finish.is_some() {
            return Routing::Pass;
        }
        let source = source_key(vk);
        if source != 0 {
            self.counts.physical_source_hook += 1;
            if down {
                self.hook_seen |= source;
            }
        }
        if (VK_F13..=VK_F16).contains(&vk) {
            self.held[(vk - VK_F13) as usize] = down;
        }
        if !self.armed && vk == VK_F13 {
            if down
                && modifiers == 0
                && self.proof_pending.is_none()
                && self.counts.original_f13_window == 0
                && self.counts.dropped == 0
                && !self.probe_pair
                && self.counts.requests == 0
                && self.counts.failed == 0
                && self.counts.blocked == 0
            {
                self.probe_down = true;
                return Routing::Consume;
            }
            if !down && self.probe_down {
                self.probe_down = false;
                if modifiers == 0 {
                    self.probe_pair = true;
                    self.proof_pending = Some(self.elapsed());
                }
                return Routing::Consume;
            }
        }
        if self.armed && input::control(vk).is_some() {
            Routing::Engine
        } else {
            Routing::Pass
        }
    }

    pub(super) fn mouse_hook(
        &mut self,
        msg: u32,
        data: u32,
        flags: u32,
        time: u32,
        own: bool,
    ) -> Routing {
        if !self.ready || !recognized_mouse(msg) {
            return Routing::Pass;
        }
        let injected = flags & (LLMHF_INJECTED | LLMHF_LOWER_IL_INJECTED) != 0;
        let value = (data >> 16) as i16 as i32;
        self.counts.mouse_hook += 1;
        self.record(Record {
            receipt_ms: 0,
            source_time: Some(time),
            path: "LL_MOUSE",
            own_generated: own,
            injected: Some(injected),
            device_present: None,
            flags,
            kind: Kind::Mouse {
                message: msg,
                data: value,
            },
        });
        if own || injected || self.finish.is_some() {
            return Routing::Pass;
        }
        self.hook_seen |= mouse_bits(msg, value);
        // This diagnostic exercises only complete game taps/clicks. Do not
        // start held R/Ctrl deposit or axe sequences in an owned capture.
        if self.game && matches!(msg, WM_MBUTTONDOWN | WM_MBUTTONUP) {
            return Routing::Pass;
        }
        if self.armed {
            Routing::Engine
        } else {
            Routing::Pass
        }
    }

    pub(super) fn raw(&mut self, observation: Option<input::RawObservation>) {
        if !self.ready {
            return;
        }
        let Some(observation) = observation else {
            self.counts.raw_errors += 1;
            self.notice("RAW_READ_FAILED; raw evidence unavailable");
            return;
        };
        let (kind, flags, bits) = match observation.event {
            input::RawEvent::Key { vk, down, flags } if recognized_key(vk) => (
                Kind::Key { vk, down },
                flags as u32,
                if down { source_key(vk) } else { 0 },
            ),
            input::RawEvent::Mouse { flags, data } if flags != 0 => {
                // RAWMOUSE button flags, not low-level injection flags.
                let bits = u16::from(flags & 0x0001 != 0) << 6
                    | u16::from(flags & 0x0004 != 0) << 7
                    | u16::from(flags & 0x0010 != 0) << 8
                    | if flags & 0x0400 != 0 {
                        if data > 0 {
                            1 << 4
                        } else if data < 0 {
                            1 << 5
                        } else {
                            0
                        }
                    } else {
                        0
                    };
                (
                    Kind::Mouse {
                        message: WM_INPUT,
                        data: data as i32,
                    },
                    flags as u32,
                    bits,
                )
            }
            input::RawEvent::Other(kind) => {
                let _ = kind;
                return;
            }
            _ => return,
        };
        self.counts.raw += 1;
        if !observation.own_generated {
            self.raw_seen |= bits;
        }
        self.record(Record {
            receipt_ms: 0,
            source_time: Some(observation.time),
            path: "RAW",
            own_generated: observation.own_generated,
            injected: None,
            device_present: Some(observation.device_present),
            flags,
            kind,
        });
    }

    pub(super) fn key_result(&mut self, vk: u16, down: bool, consumed: bool, own: bool, time: u32) {
        if !self.ready || own || vk != VK_F13 {
            return;
        }
        if !consumed {
            self.expected_f13_window[usize::from(!down)] += 1;
        }
        self.record(Record {
            receipt_ms: 0,
            source_time: Some(time),
            path: "LL_ROUTE",
            own_generated: false,
            injected: None,
            device_present: None,
            flags: u32::from(consumed),
            kind: Kind::Key { vk, down },
        });
    }

    pub(super) fn window(&mut self, msg: u32, w: WPARAM, l: LPARAM, own: bool) {
        if !self.ready {
            return;
        }
        if msg == WM_CLOSE {
            self.finish(Finish::Close);
            return;
        }
        let (kind, bits, flags) =
            if matches!(msg, WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP) {
                let vk = w as u16;
                if !recognized_key(vk) {
                    return;
                }
                let down = matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN);
                if !own {
                    if vk == VK_F13 {
                        let expected = &mut self.expected_f13_window[usize::from(!down)];
                        let delivered = (l as u32 & 0xffff).max(1);
                        if *expected < delivered {
                            self.counts.original_f13_window += u64::from(delivered - *expected);
                            self.armed = false;
                            self.proof_pending = None;
                        }
                        *expected = expected.saturating_sub(delivered);
                    }
                    // Controls are window-local and work even with absent LL hooks.
                    if down && l as u64 & (1 << 30) == 0 {
                        match vk {
                            VK_RETURN => self.finish(Finish::Enter),
                            VK_ESCAPE => self.finish(Finish::Escape),
                            VK_F9 if self.finish.is_none() => self.profile_request = true,
                            _ => {}
                        }
                    }
                }
                (
                    Kind::Key { vk, down },
                    if down { source_key(vk) } else { 0 },
                    (l as u64 >> 16) as u32,
                )
            } else if recognized_mouse(msg) {
                let data = (w >> 16) as i16 as i32;
                (
                    Kind::Mouse { message: msg, data },
                    mouse_bits(msg, data),
                    w as u32 & 0xffff,
                )
            } else {
                return;
            };
        self.counts.window += 1;
        if own {
            self.counts.generated_window += 1;
        } else {
            self.window_seen |= bits;
        }
        // WM_* carries no trustworthy injected/device flag. Source time is not
        // supplied to this callback API; never substitute receipt time for it.
        self.record(Record {
            receipt_ms: 0,
            source_time: None,
            path: "WINDOW",
            own_generated: own,
            injected: None,
            device_present: None,
            flags,
            kind,
        });
    }

    pub(super) fn output(&mut self, output: &Output, stage: &'static str) {
        match stage {
            "REQUEST" => self.counts.requests += 1,
            "INSERTED" => self.counts.inserted += 1,
            "FAILED" => {
                self.counts.failed += 1;
                self.armed = false;
                self.proof_pending = None;
            }
            "BLOCKED" => {
                self.counts.blocked += 1;
                self.armed = false;
                self.proof_pending = None;
            }
            _ => return,
        }
        self.record(Record {
            receipt_ms: 0,
            source_time: None,
            path: "OUTPUT",
            own_generated: true,
            injected: None,
            device_present: None,
            flags: 0,
            kind: Kind::Output {
                output: output.clone(),
                stage,
            },
        });
    }

    pub(super) fn paint_text(&self) -> Arc<str> {
        Arc::clone(&self.paint)
    }

    fn pause(&mut self) {
        self.ready = false;
        self.armed = false;
        self.probe_down = false;
        self.probe_pair = false;
        self.proof_pending = None;
        self.held = [false; 4];
        self.profile_request = false;
        self.profile_note = "PAUSED: click inside this window to resume the same checklist.";
        self.notice("PAUSED: foreground/capture lost; output off; unrelated input not recorded");
    }

    fn finish(&mut self, reason: Finish) {
        if self.finish.is_none() {
            self.finish = Some(reason);
            self.armed = false;
            self.profile_request = false;
        }
    }

    // Pure service decision: called only after dispatch, never from a hook.
    fn service_arm(&mut self, receipt_ms: u64, contained: bool, released: bool) {
        if self.ready
            && self.finish.is_none()
            && !self.armed
            && self.probe_pair
            && self
                .proof_pending
                .is_some_and(|time| receipt_ms.saturating_sub(time) >= 100)
            && self.counts.original_f13_window == 0
            && self.counts.requests == 0
            && self.counts.failed == 0
            && self.counts.blocked == 0
            && self.counts.dropped == 0
            && !self.probe_down
            && self.held.iter().all(|held| !held)
            && contained
            && released
        {
            self.armed = true;
            self.ever_armed = true;
            self.proof_pending = None;
            self.notice("ARMED: non-injected consumed F13 pair; >=100ms suppression observation; contained and released");
        }
    }

    fn flush(&mut self, out: &mut impl Write) -> Result<(), String> {
        if self.records.is_empty() {
            return Ok(());
        }
        for record in self.records.drain(..) {
            write!(out, "BATCH receipt_ms={} source_time={:?} path={} own_generated={} injected={:?} device_present={:?} flags={:#x} ",
                record.receipt_ms, record.source_time, record.path, record.own_generated,
                record.injected, record.device_present, record.flags).map_err(log_error)?;
            match record.kind {
                Kind::Key { vk, down } => writeln!(out, "key={vk:#x} down={down}"),
                Kind::Mouse { message, data } => writeln!(out, "mouse={message:#x} data={data}"),
                Kind::Output { output, stage } => writeln!(out, "stage={stage} output={output:?}"),
                Kind::Notice(text) => writeln!(out, "{text}"),
            }
            .map_err(log_error)?;
        }
        out.flush().map_err(log_error)
    }

    fn refresh_text(&mut self) {
        let c = &self.counts;
        let status = if !self.ready {
            "PAUSED"
        } else if self.armed {
            "ARMED"
        } else {
            "OFF / PASSIVE"
        };
        let detail = if !self.ready {
            "Click inside this window to resume. No other-application input is recorded."
        } else if c.original_f13_window != 0 {
            "F13 reached window: suppression unproven; ALL INPUTS PASS THROUGH."
        } else if c.dropped != 0 {
            "Record buffer overflow: output disabled; ALL INPUTS PASS THROUGH."
        } else if c.failed != 0 || c.blocked != 0 {
            "Output failed/blocked: output disabled; remaining inputs are passive."
        } else if self.armed {
            "Contained mappings enabled. Delivery below is NOT an in-game-effect claim."
        } else if self.proof_pending.is_some() {
            "Probe pair consumed. Release controls; checking suppression/containment."
        } else {
            "No interception proof yet. ALL INPUTS PASS THROUGH (except F13 probe)."
        };
        // Masks are observed source events by path; raw/window are NOT proof of
        // genuine physical input. Own generated events never set any mask.
        let observed = self.hook_seen | self.raw_seen | self.window_seen;
        let mark = |bit| if observed & bit != 0 { 'x' } else { '-' };
        self.paint = Arc::from(format!(
            "{status} | {} (capture only)\n{detail}\nLL key/mouse: {}/{}  Raw: {}  Window: {}\nSeen (any path): rear[{}] front[{}] tilt L[{}]/R[{}] wheel U[{}]/D[{}]\nClicks L[{}]/R[{}]/M[{}] Ctrl[{}]. Raw/window are not physical proof.\nOutput request/insert/fail/block: {}/{}/{}/{}; own window delivery: {}\n{}\n\n{}",
            if self.game { "GAME" } else { "DESKTOP" },
            c.key_hook,
            c.mouse_hook,
            c.raw,
            c.window,
            mark(1),
            mark(2),
            mark(4),
            mark(8),
            mark(16),
            mark(32),
            mark(64),
            mark(128),
            mark(256),
            mark(512),
            c.requests,
            c.inserted,
            c.failed,
            c.blocked,
            c.generated_window,
            self.profile_note,
            CHECKLIST
        ));
    }
}

fn log_error(error: io::Error) -> String {
    format!("Physical batch stdout: {error}")
}

struct ExitEvent(HANDLE);
impl Drop for ExitEvent {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

fn contained(hwnd: HWND) -> bool {
    unsafe { GetForegroundWindow() == hwnd && GetCapture() == hwnd }
}

pub(super) fn run() -> Result<(), String> {
    let previous = unsafe { GetForegroundWindow() };
    let exit = ExitEvent(unsafe { CreateEventW(null(), 1, 0, null()) });
    if exit.0.is_null() {
        return Err(input::error("Creating physical batch exit event"));
    }
    let mut session = Session::create(true, exit.0)?;
    let hwnd = session.state.hwnd;
    session.state.batch = Some(Batch::new());
    session.prepare_batch_window()?;
    // This is not synthetic smoke: source_keys/source_mouse remain untouched.
    unsafe {
        SetWindowTextW(
            hwnd,
            input::wide("Mouse profiles: physical batch (Enter finishes)").as_ptr(),
        );
        ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
        SetFocus(hwnd);
        if GetForegroundWindow() == hwnd {
            SetCapture(hwnd);
        }
    }
    let stdout = io::stdout();
    let mut out = stdout.lock();
    let mut result = (|| {
        if !contained(hwnd) || unsafe { IsWindowVisible(hwnd) } == 0 {
            return Err(
                "Physical batch could not acquire visible foreground + capture; no output enabled"
                    .into(),
            );
        }
        // Session::create sampled the previous application. This owned capture
        // starts in general mode regardless of what was foreground before it.
        let process = input::foreground_process();
        session.state.select_profile(process.as_deref());
        let batch = session.state.batch.as_mut().expect("batch session");
        batch.ready = true;
        batch.refresh_text();
        unsafe {
            UpdateWindow(hwnd);
        }
        writeln!(
            out,
            "PHYSICAL_BATCH_READY hwnd={:#x} pid={}",
            hwnd as usize,
            unsafe { GetCurrentProcessId() }
        )
        .map_err(log_error)?;
        out.flush().map_err(log_error)?;
        let mut paint_due = input::now();
        while !session.stopped() {
            let time = input::now();
            if !contained(hwnd) {
                if session.state.batch.as_ref().expect("batch session").ready {
                    session.state.batch.as_mut().expect("batch session").pause();
                }
                // Never activate another app or steal focus. Capture can be
                // reacquired only after the user returns to this owned window.
                if unsafe { GetForegroundWindow() } == hwnd {
                    unsafe {
                        SetCapture(hwnd);
                    }
                }
                if contained(hwnd) {
                    while let Some(effect) = session.state.adapter.pop() {
                        session
                            .state
                            .batch
                            .as_mut()
                            .expect("batch session")
                            .output(&effect.output, "BLOCKED");
                    }
                    let game = session.state.batch.as_ref().expect("batch session").game;
                    session.state.engine = crate::engine::Engine::new(
                        input::now(),
                        Some(if game {
                            "FSD-Win64-Shipping.exe"
                        } else {
                            "mouse-profiles.exe"
                        }),
                        &mut session.state.adapter,
                    );
                    if let Some(capture) = &mut session.state.smoke {
                        capture.lost = false;
                    }
                    let batch = session.state.batch.as_mut().expect("batch session");
                    batch.ready = true;
                    batch.profile_note = "Recording resumed; continue checklist / Enter finishes.";
                    batch
                        .notice("RESUMED_PASSIVE: fresh interception proof required before output");
                } else {
                    session.turn()?;
                    let batch = session.state.batch.as_mut().expect("batch session");
                    batch.flush(&mut out)?;
                    if time >= paint_due {
                        batch.refresh_text();
                        unsafe {
                            InvalidateRect(hwnd, null(), 0);
                        }
                        paint_due = time + 100;
                    }
                    session.wait(time + 25)?;
                    continue;
                }
            }
            if session
                .state
                .batch
                .as_ref()
                .expect("batch session")
                .finish
                .is_some()
            {
                break;
            }
            session.turn()?;
            if !contained(hwnd) {
                continue;
            }
            let tracker = &session.state.adapter.tracker;
            let released = tracker
                .held()
                .is_some_and(|held| held.into_iter().all(|held| !held))
                && tracker.modifiers() == 0;
            let idle = session.state.engine.active_count() == 0
                && session.state.engine.scroll_direction().is_none()
                && session.state.adapter.len == 0;
            let batch = session.state.batch.as_mut().expect("batch session");
            batch.service_arm(batch.elapsed(), true, released);
            let profile = if std::mem::take(&mut batch.profile_request) {
                if idle && released && batch.held.iter().all(|held| !held) && batch.finish.is_none()
                {
                    batch.game = !batch.game;
                    batch.profile_note =
                        "Capture-local profile changed. Normal application selection is unchanged.";
                    Some(batch.game)
                } else {
                    batch.profile_note = "F9 ignored: release source controls/modifiers and wait until actions finish.";
                    batch.notice("PROFILE_REQUEST_IGNORED: engine active or controls not released");
                    None
                }
            } else {
                None
            };
            if let Some(game) = profile {
                let process = if game {
                    Some("FSD-Win64-Shipping.exe".to_owned())
                } else {
                    input::foreground_process()
                };
                session.state.select_profile(process.as_deref());
                session
                    .state
                    .batch
                    .as_mut()
                    .expect("batch session")
                    .notice(if game {
                        "CAPTURE_PROFILE_GAME"
                    } else {
                        "CAPTURE_PROFILE_DESKTOP"
                    });
            }
            let time = input::now();
            let batch = session.state.batch.as_mut().expect("batch session");
            batch.flush(&mut out)?;
            if time >= paint_due {
                batch.refresh_text();
                unsafe {
                    InvalidateRect(hwnd, null(), 0);
                }
                paint_due = time + 100;
            }
            if batch.finish.is_some() {
                break;
            }
            session.wait(time + 25)?;
        }
        Ok(())
    })();
    // No further engine action is pumped after a finish, error, or cancellation.
    session.state.stopping = true;
    if let Some(batch) = &mut session.state.batch {
        batch.armed = false;
    }
    let cleanup = smoke::cleanup(&mut session);
    if let Err(error) = &cleanup
        && result.is_ok()
    {
        result = Err(error.clone());
    }
    if let Some(batch) = &mut session.state.batch {
        batch.ready = false;
        if let Err(error) = batch.flush(&mut out)
            && result.is_ok()
        {
            result = Err(error);
        }
    }
    let hooks = session.remove_hooks();
    let hooks_removed = hooks.is_ok();
    if let Err(error) = hooks
        && result.is_ok()
    {
        result = Err(error);
    }
    if unsafe { GetCapture() } == hwnd {
        unsafe {
            ReleaseCapture();
        }
    }
    if unsafe { GetForegroundWindow() } == hwnd && !previous.is_null() {
        unsafe {
            SetForegroundWindow(previous);
        }
    }
    let batch = session.state.batch.take().expect("batch session");
    let counts = batch.counts;
    let finish = batch.finish;
    let ever_armed = batch.ever_armed;
    let probe_pair = batch.probe_pair;
    drop(session);
    let window_closed = unsafe { IsWindow(hwnd) } == 0;
    if !window_closed && result.is_ok() {
        result = Err("Physical batch owned window did not close".into());
    }
    let summary = writeln!(out,
        "PHYSICAL_BATCH_RESULT finish={finish:?} ever_armed={ever_armed} noninjected_source_hook={} probe_pair={probe_pair} original_f13_window={} ll_key={} ll_mouse={} raw={} window={} own_window_delivery={} output_request={} inserted={} failed={} blocked={} raw_errors={} dropped={} cleanup_ok={} hooks_removed={hooks_removed} owned_window_closed={window_closed} native_pass_claim=false",
        counts.physical_source_hook, counts.original_f13_window, counts.key_hook, counts.mouse_hook,
        counts.raw, counts.window, counts.generated_window, counts.requests, counts.inserted,
        counts.failed, counts.blocked, counts.raw_errors, counts.dropped, cleanup.is_ok())
        .and_then(|()| out.flush()).map_err(log_error);
    if let Err(error) = summary
        && result.is_ok()
    {
        result = Err(error);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready() -> Batch {
        let mut batch = Batch::new();
        batch.ready = true;
        batch
    }

    fn probe(batch: &mut Batch) {
        assert_eq!(
            batch.key_hook(VK_F13, true, 0, 10, false, 0),
            Routing::Consume
        );
        assert_eq!(
            batch.key_hook(VK_F13, false, 0, 20, false, 0),
            Routing::Consume
        );
    }

    #[test]
    fn arming_requires_noninjected_pair_grace_containment_and_release() {
        let mut batch = ready();
        assert_eq!(
            batch.key_hook(VK_F13, true, LLKHF_INJECTED, 1, false, 0),
            Routing::Pass
        );
        assert_eq!(
            batch.key_hook(VK_F13, false, LLKHF_INJECTED, 2, false, 0),
            Routing::Pass
        );
        batch.service_arm(1000, true, true);
        assert!(!batch.armed);
        assert_eq!(batch.key_hook(VK_F13, true, 0, 3, false, 1), Routing::Pass);
        assert_eq!(batch.key_hook(VK_F13, false, 0, 4, false, 1), Routing::Pass);
        probe(&mut batch);
        let paired = batch.proof_pending.unwrap();
        batch.service_arm(paired + 99, true, true);
        assert!(!batch.armed);
        batch.service_arm(paired + 100, false, true);
        assert!(!batch.armed);
        batch.service_arm(paired + 100, true, false);
        assert!(!batch.armed);
        batch.service_arm(paired + 100, true, true);
        assert!(batch.armed);
        assert_eq!(
            batch.key_hook(VK_F14, true, 0, 30, false, 0),
            Routing::Engine
        );
    }

    #[test]
    fn own_output_never_seeds_source_or_progress() {
        let mut batch = ready();
        assert_eq!(
            batch.key_hook(VK_F13, true, LLKHF_INJECTED, 1, true, 0),
            Routing::Pass
        );
        assert_eq!(
            batch.mouse_hook(WM_LBUTTONDOWN, 0, LLMHF_INJECTED, 2, true),
            Routing::Pass
        );
        batch.raw(Some(input::RawObservation {
            time: 3,
            device_present: true,
            own_generated: true,
            test_source: false,
            event: input::RawEvent::Key {
                vk: VK_F13,
                down: true,
                flags: 0,
            },
        }));
        batch.window(WM_KEYDOWN, VK_F13 as WPARAM, 0, true);
        batch.window(WM_KEYDOWN, VK_RETURN as WPARAM, 0, true);
        batch.service_arm(1000, true, true);
        assert!(!batch.armed);
        assert!(!batch.probe_down);
        assert_eq!(batch.hook_seen | batch.raw_seen | batch.window_seen, 0);
        assert_eq!(batch.counts.physical_source_hook, 0);
        assert_eq!(batch.counts.original_f13_window, 0);
        assert_eq!(batch.counts.generated_window, 2);
        assert_eq!(batch.finish, None);
    }

    #[test]
    fn source_window_contradiction_prevents_and_revokes_arming() {
        let mut batch = ready();
        probe(&mut batch);
        let paired = batch.proof_pending.unwrap();
        batch.window(WM_KEYDOWN, VK_F13 as WPARAM, 0, false);
        batch.service_arm(paired + 100, true, true);
        assert!(!batch.armed);
        let mut armed = ready();
        probe(&mut armed);
        armed.service_arm(armed.proof_pending.unwrap() + 100, true, true);
        assert!(armed.armed);
        armed.window(WM_KEYUP, VK_F13 as WPARAM, 0, false);
        assert!(!armed.armed);
    }

    #[test]
    fn modified_f13_passthrough_is_expected_not_failed_suppression() {
        let mut batch = ready();
        probe(&mut batch);
        batch.service_arm(batch.proof_pending.unwrap() + 100, true, true);
        assert!(batch.armed);
        batch.key_result(VK_F13, true, false, false, 30);
        batch.key_result(VK_F13, false, false, false, 40);
        batch.window(WM_KEYDOWN, VK_F13 as WPARAM, 1, false);
        batch.window(WM_KEYUP, VK_F13 as WPARAM, 1, false);
        assert!(batch.armed);
        assert_eq!(batch.counts.original_f13_window, 0);
        assert_eq!(batch.expected_f13_window, [0, 0]);
    }

    #[test]
    fn controller_finishes_without_hooks_and_ignores_own_or_repeat() {
        for (message, key, expected) in [
            (WM_KEYDOWN, VK_RETURN, Finish::Enter),
            (WM_SYSKEYDOWN, VK_ESCAPE, Finish::Escape),
            (WM_CLOSE, 0, Finish::Close),
        ] {
            let mut batch = ready();
            batch.armed = true;
            batch.window(WM_KEYDOWN, VK_F9 as WPARAM, 0, false);
            assert!(batch.profile_request);
            batch.window(message, key as WPARAM, 0, false);
            assert_eq!(batch.finish, Some(expected));
            assert!(!batch.armed);
            assert!(!batch.profile_request);
        }
        let mut batch = ready();
        batch.window(WM_KEYDOWN, VK_RETURN as WPARAM, 1 << 30, false);
        assert_eq!(batch.finish, None);
    }

    #[test]
    fn game_middle_is_passive_and_failed_output_cannot_rearm() {
        let mut batch = ready();
        probe(&mut batch);
        batch.service_arm(batch.proof_pending.unwrap() + 100, true, true);
        batch.game = true;
        assert_eq!(
            batch.mouse_hook(WM_MBUTTONDOWN, 0, 0, 30, false),
            Routing::Pass
        );
        assert_eq!(
            batch.mouse_hook(WM_MBUTTONUP, 0, 0, 40, false),
            Routing::Pass
        );
        assert_eq!(
            batch.mouse_hook(WM_LBUTTONDOWN, 0, 0, 50, false),
            Routing::Engine
        );
        batch.output(&Output::KeyTap(crate::Key::Space), "BLOCKED");
        assert!(!batch.armed);
        batch.service_arm(10_000, true, true);
        assert!(!batch.armed);
        assert_eq!(batch.counts.blocked, 1);
    }

    #[test]
    fn passive_raw_evidence_does_not_prove_interception() {
        let mut batch = ready();
        for down in [true, false] {
            batch.raw(Some(input::RawObservation {
                time: 10,
                device_present: true,
                own_generated: false,
                test_source: false,
                event: input::RawEvent::Key {
                    vk: VK_F13,
                    down,
                    flags: 0,
                },
            }));
        }
        batch.service_arm(1000, true, true);
        assert!(!batch.armed);
        assert!(!batch.probe_pair);
        assert_eq!(batch.raw_seen, 1);
        assert_eq!(batch.counts.key_hook, 0);
        assert_eq!(
            batch.mouse_hook(WM_MOUSEWHEEL, 120 << 16, 0, 20, false),
            Routing::Pass
        );
        assert_eq!(batch.counts.requests, 0);
    }

    #[test]
    fn focus_loss_pauses_without_finishing_and_requires_fresh_proof() {
        let mut batch = ready();
        probe(&mut batch);
        batch.service_arm(batch.proof_pending.unwrap() + 100, true, true);
        assert!(batch.armed);
        batch.pause();
        assert!(!batch.ready);
        assert!(!batch.armed);
        assert_eq!(batch.finish, None);
        batch.ready = true;
        batch.service_arm(10_000, true, true);
        assert!(!batch.armed);
        probe(&mut batch);
        batch.service_arm(batch.proof_pending.unwrap() + 100, true, true);
        assert!(batch.armed);
    }
}
