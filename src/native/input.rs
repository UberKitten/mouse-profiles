use crate::{Control, Direction, InputError, Key, MouseButton, Output};
use std::{
    mem::{size_of, size_of_val},
    ptr::null_mut,
    sync::LazyLock,
};
use windows_sys::Win32::{
    Foundation::*,
    System::{StationsAndDesktops::*, SystemInformation::GetTickCount64, Threading::*},
    UI::{
        Input::{KeyboardAndMouse::*, *},
        WindowsAndMessaging::*,
    },
};

// Output and test-source tags are deliberately distinct. Foreign injected events
// remain eligible, regardless of LLKHF_INJECTED/LLMHF_INJECTED.
pub(super) const OWN_MARKER: usize = 0x4D50_5253_4F55_5431;
pub(super) const TEST_MARKER: usize = 0x4D50_5253_5445_5331;
static MARKERS: LazyLock<(usize, usize)> = LazyLock::new(|| {
    let process = (unsafe { GetCurrentProcessId() } as usize) << 16;
    (OWN_MARKER ^ process, TEST_MARKER ^ process)
});
pub(super) fn initialize_markers() {
    LazyLock::force(&MARKERS);
}
fn stamp(marker: usize) -> usize {
    match marker {
        OWN_MARKER => MARKERS.0,
        TEST_MARKER => MARKERS.1,
        _ => marker,
    }
}
pub(super) fn now() -> u64 {
    unsafe { GetTickCount64() }
}
pub(super) fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}
pub(super) fn copy_wide(target: &mut [u16], text: &str) {
    let count = target.len().saturating_sub(1);
    for (to, from) in target.iter_mut().take(count).zip(text.encode_utf16()) {
        *to = from;
    }
}
pub(super) fn error(context: &str) -> String {
    format!("{context}: Windows error {}", unsafe { GetLastError() })
}
pub(super) fn own(marker: usize) -> bool {
    // Mouse LL delivery can truncate this ULONG_PTR; raw input is DWORD-sized.
    marker as u32 == stamp(OWN_MARKER) as u32
}
pub(super) fn test_source(marker: usize) -> bool {
    marker as u32 == stamp(TEST_MARKER) as u32
}
pub(super) fn control(vk: u16) -> Option<Control> {
    match vk {
        VK_F13 => Some(Control::Rear),
        VK_F14 => Some(Control::Front),
        VK_F15 => Some(Control::TiltLeft),
        VK_F16 => Some(Control::TiltRight),
        _ => None,
    }
}
pub(super) fn specific_vk(vk: u16, scan: u16, extended: bool) -> u16 {
    match vk {
        VK_CONTROL => {
            if extended {
                VK_RCONTROL
            } else {
                VK_LCONTROL
            }
        }
        VK_MENU => {
            if extended {
                VK_RMENU
            } else {
                VK_LMENU
            }
        }
        VK_SHIFT => {
            if scan == 0x36 {
                VK_RSHIFT
            } else {
                VK_LSHIFT
            }
        }
        _ => vk,
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) enum RawEvent {
    Key { vk: u16, down: bool, flags: u16 },
    Mouse { flags: u16, data: i16 },
    Other(u32),
}

#[derive(Clone, Copy, Debug)]
pub(super) struct RawObservation {
    pub time: u32,
    pub device_present: bool,
    pub own_generated: bool,
    pub test_source: bool,
    pub event: RawEvent,
}

pub(super) struct Tracker {
    keys: [bool; 256],
    times: [u32; 256],
    desktop: Option<[u16; 256]>,
    accessible: bool,
    raw_ok: bool,
}

fn bootstrap_keys(mut state: impl FnMut(u16) -> i16) -> [bool; 256] {
    let mut keys = [false; 256];
    // Reserved source keys require an observed transition. Async keyboard state
    // can reflect historical injection, not a physically held device control.
    for vk in [
        VK_LBUTTON,
        VK_RBUTTON,
        VK_MBUTTON,
        VK_LCONTROL,
        VK_RCONTROL,
        VK_LSHIFT,
        VK_RSHIFT,
        VK_LMENU,
        VK_RMENU,
        VK_LWIN,
        VK_RWIN,
    ] {
        // Only the sign bit means currently down; the low history bit is not
        // a hold, and Windows documents it as unreliable across processes.
        keys[vk as usize] = state(vk) < 0;
    }
    keys
}
impl Tracker {
    pub(super) fn new() -> Self {
        let keys = bootstrap_keys(|vk| unsafe { GetAsyncKeyState(vk as i32) });
        let desktop = user_object_name(unsafe { GetThreadDesktop(GetCurrentThreadId()) });
        Self {
            keys,
            times: [0; 256],
            desktop,
            accessible: false,
            raw_ok: true,
        }
    }
    pub(super) fn held(&self) -> Option<[bool; 5]> {
        (self.accessible && self.raw_ok).then(|| {
            [
                self.keys[VK_F13 as usize],
                self.keys[VK_F14 as usize],
                self.keys[VK_LBUTTON as usize],
                self.keys[VK_RBUTTON as usize],
                self.keys[VK_MBUTTON as usize],
            ]
        })
    }
    pub(super) fn modifiers(&self) -> u8 {
        let any = |left: u16, right: u16| self.keys[left as usize] || self.keys[right as usize];
        u8::from(any(VK_LCONTROL, VK_RCONTROL))
            | (u8::from(any(VK_LSHIFT, VK_RSHIFT)) << 1)
            | (u8::from(any(VK_LMENU, VK_RMENU)) << 2)
            | (u8::from(any(VK_LWIN, VK_RWIN)) << 3)
    }
    pub(super) fn key(&mut self, vk: u16, down: bool, time: u32) {
        if let Some(value) = self.keys.get_mut(vk as usize) {
            *value = down;
            self.times[vk as usize] = time;
        }
    }
    pub(super) fn button(&mut self, control: Control, down: bool, time: u32) {
        if let Some(vk) = match control {
            Control::Primary => Some(VK_LBUTTON),
            Control::Secondary => Some(VK_RBUTTON),
            Control::Middle => Some(VK_MBUTTON),
            _ => None,
        } {
            self.key(vk, down, time);
        }
    }
    pub(super) fn invalidate(&mut self) {
        self.keys.fill(false);
        self.raw_ok = false;
    }
    pub(super) fn desktop(&self) -> Option<[u16; 256]> {
        self.desktop
    }
    pub(super) fn set_accessible(&mut self, accessible: bool) {
        self.accessible = accessible;
        if !accessible {
            self.keys.fill(false);
        }
    }
    pub(super) fn refresh_desktop(&mut self) {
        self.set_accessible(desktop_accessible(&self.desktop));
    }
    fn raw_release(&mut self, vk: u16, time: u32) {
        let index = vk as usize;
        // A queued older raw break cannot clear a newer hook make. An equal-ms
        // break contradicting a held hook state has no knowable cross-path
        // order: report input-query failure rather than sustain an unknown hold.
        if index < self.keys.len() {
            let elapsed = time.wrapping_sub(self.times[index]) as i32;
            if elapsed > 0 {
                self.keys[index] = false;
            } else if elapsed == 0 && self.keys[index] {
                self.invalidate();
            }
        }
    }
    pub(super) unsafe fn raw(&mut self, l: LPARAM, observe: bool) -> Option<RawObservation> {
        let Some(observation) = (unsafe { read_raw(l, GetCurrentProcessId()) }) else {
            self.invalidate();
            return None;
        };
        self.observe_raw(observation);
        observe.then_some(observation)
    }
    pub(super) fn observe_raw(&mut self, observation: RawObservation) {
        self.raw_ok = true;
        if observation.own_generated {
            return;
        }
        match observation.event {
            RawEvent::Key { vk, down: false, .. } => self.raw_release(vk, observation.time),
            RawEvent::Mouse { flags, .. } => {
                for (mask, vk) in [
                    (0x0002, VK_LBUTTON),
                    (0x0008, VK_RBUTTON),
                    (0x0020, VK_MBUTTON),
                ] {
                    if flags & mask != 0 {
                        self.raw_release(vk, observation.time);
                    }
                }
            }
            _ => {}
        }
    }
}
pub(super) fn desktop_accessible(expected: &Option<[u16; 256]>) -> bool {
    let input = unsafe { OpenInputDesktop(0, 0, DESKTOP_READOBJECTS) };
    let name = if input.is_null() {
        None
    } else {
        let name = user_object_name(input);
        unsafe { CloseDesktop(input); }
        name
    };
    name.is_some() && name.as_ref() == expected.as_ref()
}


pub(super) fn own_raw_marker(owner: u32) -> u32 {
    (OWN_MARKER ^ ((owner as usize) << 16)) as u32
}

pub(super) unsafe fn read_raw(l: LPARAM, owner: u32) -> Option<RawObservation> {
    let mut raw = RAWINPUT::default();
    let mut bytes = size_of::<RAWINPUT>() as u32;
    let got = unsafe {
        GetRawInputData(
            l as HRAWINPUT,
            RID_INPUT,
            (&mut raw as *mut RAWINPUT).cast(),
            &mut bytes,
            size_of::<RAWINPUTHEADER>() as u32,
        )
    };
    if got == u32::MAX || got < size_of::<RAWINPUTHEADER>() as u32 {
        return None;
    }
    let (extra, event) = if raw.header.dwType == RIM_TYPEKEYBOARD {
        if got < (size_of::<RAWINPUTHEADER>() + size_of::<RAWKEYBOARD>()) as u32 {
            return None;
        }
        let keyboard = unsafe { raw.data.keyboard };
        (
            keyboard.ExtraInformation,
            RawEvent::Key {
                vk: specific_vk(keyboard.VKey, keyboard.MakeCode, keyboard.Flags & 2 != 0),
                down: keyboard.Flags & 1 == 0,
                flags: keyboard.Flags,
            },
        )
    } else if raw.header.dwType == RIM_TYPEMOUSE {
        if got < (size_of::<RAWINPUTHEADER>() + size_of::<RAWMOUSE>()) as u32 {
            return None;
        }
        let mouse = unsafe { raw.data.mouse };
        (
            mouse.ulExtraInformation,
            RawEvent::Mouse {
                flags: unsafe { mouse.Anonymous.Anonymous.usButtonFlags },
                data: unsafe { mouse.Anonymous.Anonymous.usButtonData } as i16,
            },
        )
    } else {
        (0, RawEvent::Other(raw.header.dwType))
    };
    Some(RawObservation {
        time: unsafe { GetMessageTime() } as u32,
        device_present: !raw.header.hDevice.is_null(),
        own_generated: extra == own_raw_marker(owner),
        test_source: extra == (TEST_MARKER ^ ((owner as usize) << 16)) as u32,
        event,
    })
}
pub(super) fn user_object_name(object: HANDLE) -> Option<[u16; 256]> {
    if object.is_null() {
        return None;
    }
    let mut name = [0; 256];
    let mut needed = 0;
    (unsafe {
        GetUserObjectInformationW(
            object,
            UOI_NAME,
            name.as_mut_ptr().cast(),
            size_of_val(&name) as u32,
            &mut needed,
        )
    } != 0)
        .then_some(name)
}
pub(super) fn register_raw(hwnd: HWND) -> Result<(), String> {
    let devices = [
        RAWINPUTDEVICE {
            usUsagePage: 1,
            usUsage: 2,
            dwFlags: RIDEV_INPUTSINK | RIDEV_DEVNOTIFY,
            hwndTarget: hwnd,
        },
    ];
    if unsafe {
        RegisterRawInputDevices(
            devices.as_ptr(),
            devices.len() as u32,
            size_of::<RAWINPUTDEVICE>() as u32,
        )
    } == 0
    {
        Err(error("Registering physical release observation"))
    } else {
        Ok(())
    }
}
pub(super) fn unregister_raw() {
    let devices = [
        RAWINPUTDEVICE {
            usUsagePage: 1,
            usUsage: 2,
            dwFlags: RIDEV_REMOVE,
            hwndTarget: null_mut(),
        },
    ];
    unsafe {
        RegisterRawInputDevices(
            devices.as_ptr(),
            devices.len() as u32,
            size_of::<RAWINPUTDEVICE>() as u32,
        );
    }
}
pub(super) fn foreground_process() -> Option<String> {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_null() {
            return None;
        }
        let mut pid = 0;
        if GetWindowThreadProcessId(hwnd, &mut pid) == 0 || pid == 0 {
            return None;
        }
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return None;
        }
        let mut path = [0u16; 32768];
        let mut count = path.len() as u32;
        let ok = QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut count);
        CloseHandle(process);
        if ok == 0 {
            return None;
        }
        let path = &path[..count as usize];
        let start = path
            .iter()
            .rposition(|&ch| ch == b'\\' as u16 || ch == b'/' as u16)
            .map_or(0, |i| i + 1);
        String::from_utf16(&path[start..]).ok()
    }
}

pub(super) fn keyboard(vk: u16, down: bool, marker: usize) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: if down { 0 } else { KEYEVENTF_KEYUP },
                time: 0,
                dwExtraInfo: stamp(marker),
            },
        },
    }
}
pub(super) fn mouse(flags: u32, data: u32, marker: usize) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: 0,
                dy: 0,
                mouseData: data,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: stamp(marker),
            },
        },
    }
}
fn key_vk(key: Key) -> u16 {
    match key {
        Key::Space => VK_SPACE,
        Key::E => b'E' as u16,
        Key::R => b'R' as u16,
        Key::LeftCtrl => VK_LCONTROL,
        Key::B => b'B' as u16,
    }
}
pub(super) fn encode(output: &Output) -> Result<([INPUT; 2], usize), InputError> {
    let empty = INPUT::default();
    Ok(match output {
        Output::KeyTap(key) => (
            [
                keyboard(key_vk(*key), true, OWN_MARKER),
                keyboard(key_vk(*key), false, OWN_MARKER),
            ],
            2,
        ),
        Output::KeyDown(key) => ([keyboard(key_vk(*key), true, OWN_MARKER), empty], 1),
        Output::KeyUp(key) => ([keyboard(key_vk(*key), false, OWN_MARKER), empty], 1),
        Output::Click(button) => {
            let (down, up, data) = match button {
                MouseButton::Primary => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, 0),
                MouseButton::Secondary => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, 0),
                MouseButton::Back => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, XBUTTON1 as u32),
                MouseButton::Forward => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, XBUTTON2 as u32),
            };
            (
                [mouse(down, data, OWN_MARKER), mouse(up, data, OWN_MARKER)],
                2,
            )
        }
        Output::Wheel { direction, power } => {
            // WM_MOUSEWHEEL exposes a signed 16-bit delta, even though
            // MOUSEINPUT.mouseData is a DWORD. 256 * 120 fits both directions.
            if *power > 8 {
                return Err(InputError);
            }
            let delta = (120i32 << *power) * if *direction == Direction::Up { 1 } else { -1 };
            (
                [mouse(MOUSEEVENTF_WHEEL, delta as u32, OWN_MARKER), empty],
                1,
            )
        }
    })
}
pub(super) fn send(inputs: &[INPUT], capture: Option<HWND>) -> Result<(), InputError> {
    if capture.is_some_and(|hwnd| unsafe { GetForegroundWindow() } != hwnd) {
        return Err(InputError);
    }
    if unsafe {
        SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            size_of::<INPUT>() as i32,
        )
    } != inputs.len() as u32
    {
        Err(InputError)
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wheel_chunk_is_exact_bounded_and_does_not_move_pointer() {
        for (direction, expected) in [(Direction::Up, 30_720), (Direction::Down, -30_720)] {
            let (inputs, count) = encode(&Output::Wheel {
                direction,
                power: 8,
            })
            .unwrap();
            assert_eq!(count, 1);
            assert_eq!(inputs[0].r#type, INPUT_MOUSE);
            let native = unsafe { inputs[0].Anonymous.mi };
            assert_eq!(native.mouseData as i32, expected);
            assert_eq!(native.mouseData as i16 as i32, expected);
            assert_eq!(native.dwFlags, MOUSEEVENTF_WHEEL);
            assert_eq!((native.dx, native.dy), (0, 0));
            assert!(own(native.dwExtraInfo));
        }
        assert!(
            encode(&Output::Wheel {
                direction: Direction::Up,
                power: 9
            })
            .is_err()
        );
    }
    #[test]
    fn only_our_output_marker_is_ineligible() {
        assert!(own(stamp(OWN_MARKER)));
        assert!(!own(stamp(TEST_MARKER)));
        assert!(!own(stamp(OWN_MARKER) ^ (1 << 16)));
        assert!(!own(0));
        assert!(!own(0x1234));
        // Injection flags are intentionally not part of this predicate.
    }
    #[test]
    fn windows_truncated_or_sign_extended_tags_do_not_reenter_the_engine() {
        let output = stamp(OWN_MARKER) as u32;
        let source = stamp(TEST_MARKER) as u32;
        for tag in [output as usize, (output as i32 as isize) as usize] {
            assert!(own(tag));
            assert!(!test_source(tag));
        }
        for tag in [source as usize, (source as i32 as isize) as usize] {
            assert!(test_source(tag));
            assert!(!own(tag));
        }
        assert!(!own((output ^ (1 << 16)) as usize));
    }

    #[test]
    fn raw_release_ordering_and_equal_ms_uncertainty() {
        let mut tracker = Tracker {
            keys: [false; 256],
            times: [0; 256],
            desktop: None,
            accessible: true,
            raw_ok: true,
        };
        tracker.key(VK_F13, true, 100);
        tracker.raw_release(VK_F13, 99);
        assert!(tracker.held().unwrap()[0]);
        tracker.raw_release(VK_F13, 101);
        assert!(!tracker.held().unwrap()[0]);
        tracker.key(VK_F13, true, 200);
        tracker.raw_release(VK_F13, 200);
        assert!(tracker.held().is_none());
        assert!(!tracker.raw_ok);
    }

    #[test]
    fn async_history_does_not_create_source_hold_or_false_fallback() {
        let keys = bootstrap_keys(|vk| match vk {
            VK_F13 | VK_F14 => i16::MIN,
            VK_LCONTROL => 1,
            VK_RSHIFT => i16::MIN,
            _ => 0,
        });
        assert!(!keys[VK_F13 as usize]);
        assert!(!keys[VK_F14 as usize]);
        assert!(!keys[VK_LCONTROL as usize]); // pressed-since-last-query != down
        assert!(keys[VK_RSHIFT as usize]); // retain ordinary modifier bootstrap
        struct Probe {
            tracker: Tracker,
            emitted: usize,
        }
        impl crate::Platform for Probe {
            fn snapshot(&mut self) -> crate::Snapshot {
                crate::Snapshot {
                    held: self.tracker.held(),
                    modifiers: self.tracker.modifiers(),
                    window: Some(1),
                }
            }
            fn emit(&mut self, _: Output, _: bool) -> Result<(), InputError> {
                self.emitted += 1;
                Ok(())
            }
            fn tooltip(&mut self, _: &str) {}
            fn rate_warning(&mut self) {}
        }
        let mut platform = Probe {
            tracker: Tracker {
                keys,
                times: [0; 256],
                desktop: None,
                accessible: true,
                raw_ok: true,
            },
            emitted: 0,
        };
        platform.tracker.key(VK_RSHIFT, false, 1);
        let mut engine = crate::engine::Engine::new(0, None, &mut platform);
        platform.tracker.key(VK_F14, true, 10);
        engine.handle(
            10,
            crate::Event::Button(Control::Front, true),
            &mut platform,
        );
        engine.pump(11, &mut platform);
        assert_eq!(platform.emitted, 1);
        platform.tracker.key(VK_F14, false, 20);
        engine.handle(
            20,
            crate::Event::Button(Control::Front, false),
            &mut platform,
        );
        assert_eq!(engine.scroll_direction(), None);
        engine.pump(100, &mut platform);
        assert_eq!(platform.emitted, 1); // no phantom F13 fallback/output
        platform.tracker.key(VK_F13, true, 110);
        engine.handle(
            110,
            crate::Event::Button(Control::Rear, true),
            &mut platform,
        );
        engine.pump(111, &mut platform);
        assert_eq!(platform.emitted, 2); // fresh observed F13 still works
    }
}
