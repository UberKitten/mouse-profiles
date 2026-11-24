//! Keyboard raw input must live outside the hook process: registering it in
//! the hook process suppresses keyboard callbacks on the tested Windows host.
//! This same-binary child has no hooks, visible UI, input generation or restart.
use super::{State, input};
use std::{cell::Cell, mem::size_of, os::windows::{io::AsRawHandle, process::CommandExt}, process::{Child, Command, Stdio}, ptr::{null, null_mut}};
use windows_sys::Win32::{Foundation::*, System::{LibraryLoader::GetModuleHandleW, Threading::*}, UI::{Input::{KeyboardAndMouse::*, *}, WindowsAndMessaging::*}};

const CLASS: &str = "MouseProfilesRust.RawObserver.v1";
pub(super) const READY: u32 = WM_APP + 42;
pub(super) const KEY: u32 = WM_APP + 43;
pub(super) const INVALIDATE: u32 = WM_APP + 44;
const _: () = assert!(size_of::<usize>() == 8);

// Fixed primitive message payload, not a pointer: original time, VK, flags,
// own/device/down/test bits. The exact child HWND/PID is checked before decoding.
fn encode(observation: input::RawObservation) -> Option<LPARAM> {
    let input::RawEvent::Key { vk, down, flags } = observation.event else { return None; };
    if vk > 255 { return None; }
    Some((u64::from(observation.time)
        | (u64::from(vk) << 32)
        | (u64::from(flags) << 40)
        | (u64::from(observation.own_generated) << 56)
        | (u64::from(observation.device_present) << 57)
        | (u64::from(down) << 58)
        | (u64::from(observation.test_source) << 59)) as LPARAM)
}
fn decode(value: LPARAM) -> Option<input::RawObservation> {
    let bits = value as u64;
    if bits >> 60 != 0 { return None; }
    Some(input::RawObservation {
        time: bits as u32,
        own_generated: bits & (1 << 56) != 0,
        device_present: bits & (1 << 57) != 0,
        test_source: bits & (1 << 59) != 0,
        event: input::RawEvent::Key {
            vk: ((bits >> 32) & 255) as u16,
            flags: (bits >> 40) as u16,
            down: bits & (1 << 58) != 0,
        },
    })
}
pub(super) fn receive(state: &mut State, message: u32, sender: WPARAM, value: LPARAM) -> bool {
    let sender = sender as HWND;
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(sender, &mut pid); }
    if state.raw_observer_pid == 0 || pid != state.raw_observer_pid { return true; }
    if message == READY {
        if state.raw_observer_hwnd.is_null() { state.raw_observer_hwnd = sender; }
        return true;
    }
    if sender != state.raw_observer_hwnd { return true; }
    let observation = (message == KEY).then(|| decode(value)).flatten();
    if let Some(observation) = observation {
        state.adapter.tracker.observe_raw(observation);
        if observation.test_source && !observation.own_generated
            && matches!(observation.event, input::RawEvent::Key { vk: VK_F13, down: false, .. })
            && let Some(capture) = &mut state.smoke
        { capture.raw_rear_releases += 1; }
    } else {
        state.adapter.tracker.invalidate();
    }
    let contained = unsafe { GetForegroundWindow() } == state.hwnd && unsafe { GetCapture() } == state.hwnd;
    if contained && let Some(batch) = &mut state.batch && batch.ready { batch.raw(observation); }
    true
}

pub(super) struct Observer { child: Child, hwnd: HWND }
impl Observer {
    // State is pinned by Session. Keep only a raw pointer across dispatch,
    // which reenters the parent window procedure and updates readiness.
    pub(super) unsafe fn start(state: *mut State) -> Result<Self, String> {
        let hwnd = unsafe { (*state).hwnd };
        let executable = std::env::current_exe().map_err(|e| format!("Locating raw observer executable: {e}"))?;
        let child = Command::new(executable)
            .arg("--raw-observer").arg(std::process::id().to_string()).arg((hwnd as usize).to_string())
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW).spawn().map_err(|e| format!("Starting keyboard raw observer: {e}"))?;
        unsafe { (*state).raw_observer_pid = child.id(); }
        let mut observer = Self { child, hwnd: null_mut() };
        let deadline = input::now() + 5000;
        while unsafe { (*state).raw_observer_hwnd }.is_null() {
            observer.check()?;
            if input::now() >= deadline { return Err("Keyboard raw observer did not become ready".into()); }
            let mut message = MSG::default();
            unsafe {
                if PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) != 0 {
                    if message.message == WM_QUIT { return Err("Raw observer startup cancelled".into()); }
                    TranslateMessage(&message); DispatchMessageW(&message);
                } else {
                    let handle = observer.child.as_raw_handle() as HANDLE;
                    if MsgWaitForMultipleObjectsEx(1, &handle, deadline.saturating_sub(input::now()).min(5000) as u32, QS_ALLINPUT, MWMO_INPUTAVAILABLE) == WAIT_FAILED {
                        return Err(input::error("Waiting for keyboard raw observer"));
                    }
                }
            }
        }
        observer.hwnd = unsafe { (*state).raw_observer_hwnd };
        Ok(observer)
    }
    pub(super) fn check(&mut self) -> Result<(), String> {
        match self.child.try_wait().map_err(|e| format!("Querying keyboard raw observer: {e}"))? {
            Some(status) => Err(format!("Keyboard raw observer exited ({status}); remapping stopped")),
            None => Ok(()),
        }
    }
}
impl Drop for Observer {
    fn drop(&mut self) {
        if !self.hwnd.is_null() { unsafe { PostMessageW(self.hwnd, WM_CLOSE, 0, 0); } }
        let handle = self.child.as_raw_handle() as HANDLE;
        if self.hwnd.is_null() || unsafe { WaitForSingleObject(handle, 1000) } != WAIT_OBJECT_0 {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
    }
}

struct HelperState { owner: HWND, owner_pid: u32, hwnd: HWND, stopping: bool }
thread_local! { static HELPER: Cell<*mut HelperState> = const { Cell::new(null_mut()) }; }
unsafe extern "system" fn window_proc(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if matches!(message, WM_INPUT | WM_INPUT_DEVICE_CHANGE | WM_CLOSE) {
        HELPER.with(|slot| {
            let ptr = slot.get();
            if ptr.is_null() { return; }
            let state = unsafe { &mut *ptr };
            if message == WM_CLOSE { state.stopping = true; return; }
            let (message, value) = if message == WM_INPUT {
                match unsafe { input::read_raw(l, state.owner_pid) }.and_then(encode) {
                    Some(value) => (KEY, value),
                    None => (INVALIDATE, 0),
                }
            } else if w as u32 == 2 { (INVALIDATE, 0) } else { return; };
            if unsafe { PostMessageW(state.owner, message, state.hwnd as WPARAM, value) } == 0 { state.stopping = true; }
        });
        if message == WM_CLOSE { return 0; }
    }
    unsafe { DefWindowProcW(hwnd, message, w, l) }
}
struct HelperSession { owner: HANDLE, hwnd: HWND, module: HINSTANCE, class: Vec<u16> }
impl Drop for HelperSession {
    fn drop(&mut self) {
        unsafe {
            let device = RAWINPUTDEVICE { usUsagePage: 1, usUsage: 6, dwFlags: RIDEV_REMOVE, hwndTarget: null_mut() };
            RegisterRawInputDevices(&device, 1, size_of::<RAWINPUTDEVICE>() as u32);
            HELPER.with(|slot| slot.set(null_mut()));
            DestroyWindow(self.hwnd); UnregisterClassW(self.class.as_ptr(), self.module); CloseHandle(self.owner);
        }
    }
}
/// Internal same-binary child. It cannot generate input or install a hook.
pub(super) fn run(owner_pid: u32, owner_hwnd: usize) -> Result<(), String> {
    unsafe {
        let owner_hwnd = owner_hwnd as HWND;
        let mut actual_pid = 0;
        GetWindowThreadProcessId(owner_hwnd, &mut actual_pid);
        let mut name = [0u16; 128];
        let len = GetClassNameW(owner_hwnd, name.as_mut_ptr(), name.len() as i32);
        let valid_class = len > 0 && (name[..len as usize].iter().copied().eq(super::CLASS.encode_utf16())
            || name[..len as usize].iter().copied().eq("MouseProfilesRust.DisposableCapture.v1".encode_utf16()));
        if owner_pid == 0 || actual_pid != owner_pid || !valid_class { return Err("Invalid keyboard raw observer owner".into()); }
        let owner = OpenProcess(PROCESS_SYNCHRONIZE, 0, owner_pid);
        if owner.is_null() { return Err(input::error("Opening raw observer owner lifetime")); }
        let module = GetModuleHandleW(null());
        let class = input::wide(CLASS);
        let wc = WNDCLASSW { lpfnWndProc: Some(window_proc), hInstance: module, lpszClassName: class.as_ptr(), ..Default::default() };
        if RegisterClassW(&wc) == 0 { CloseHandle(owner); return Err(input::error("Registering raw observer window")); }
        let hwnd = CreateWindowExW(0, class.as_ptr(), null(), 0, 0, 0, 0, 0, HWND_MESSAGE, null_mut(), module, null());
        if hwnd.is_null() { UnregisterClassW(class.as_ptr(), module); CloseHandle(owner); return Err(input::error("Creating raw observer window")); }
        let mut state = HelperState { owner: owner_hwnd, owner_pid, hwnd, stopping: false };
        let session = HelperSession { owner, hwnd, module, class };
        HELPER.with(|slot| slot.set(&mut state));
        let device = RAWINPUTDEVICE { usUsagePage: 1, usUsage: 6, dwFlags: RIDEV_INPUTSINK | RIDEV_DEVNOTIFY, hwndTarget: hwnd };
        if RegisterRawInputDevices(&device, 1, size_of::<RAWINPUTDEVICE>() as u32) == 0 { return Err(input::error("Registering observer keyboard raw input")); }
        if PostMessageW(owner_hwnd, READY, hwnd as WPARAM, 0) == 0 { return Err(input::error("Announcing keyboard raw observer")); }
        while !state.stopping && WaitForSingleObject(owner, 0) != WAIT_OBJECT_0 {
            let mut message = MSG::default();
            if PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) != 0 {
                if message.message == WM_QUIT { break; }
                TranslateMessage(&message); DispatchMessageW(&message);
            } else if MsgWaitForMultipleObjectsEx(1, &owner, INFINITE, QS_ALLINPUT, MWMO_INPUTAVAILABLE) == WAIT_FAILED {
                return Err(input::error("Waiting for raw observer owner/input"));
            }
        }
        drop(session);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn raw_key_message_preserves_original_time_flags_and_source_identity() {
        let observation = input::RawObservation { time: u32::MAX, device_present: true, own_generated: false, test_source: true, event: input::RawEvent::Key { vk: VK_F13, down: false, flags: 0xabcd } };
        let decoded = decode(encode(observation).unwrap()).unwrap();
        assert_eq!(decoded.time, u32::MAX);
        assert!(decoded.device_present && decoded.test_source && !decoded.own_generated);
        assert!(matches!(decoded.event, input::RawEvent::Key { vk: VK_F13, down: false, flags: 0xabcd }));
        assert!(decode(-1).is_none());
    }
    #[test]
    fn unrelated_raw_data_cannot_be_encoded_as_a_keyboard_release() {
        let observation = input::RawObservation { time: 0, device_present: false, own_generated: true, test_source: false, event: input::RawEvent::Mouse { flags: 2, data: 0 } };
        assert!(encode(observation).is_none());
    }
}
