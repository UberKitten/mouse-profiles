use std::{ptr::null, sync::Arc};
use windows_sys::Win32::{Foundation::{CloseHandle, HANDLE}, System::Threading::{CreateEventW, ResetEvent, SetEvent}};

/// Shared ownership keeps a completion event alive until both threads are done.
pub(super) struct Signal(HANDLE);
// Windows event operations are thread-safe; only the final Arc closes it.
unsafe impl Send for Signal {}
unsafe impl Sync for Signal {}
impl Signal {
    pub(super) fn new() -> Result<Arc<Self>, String> {
        // One waiter per event. Auto-reset also makes a late previous-job
        // notification harmless rather than leaving the hook pump spinning.
        let handle = unsafe { CreateEventW(null(), 0, 0, null()) };
        if handle.is_null() { return Err(super::input::error("Creating native worker completion")); }
        Ok(Arc::new(Self(handle)))
    }
    pub(super) fn handle(&self) -> HANDLE { self.0 }
    pub(super) fn set(&self) { unsafe { SetEvent(self.0); } }
    pub(super) fn reset(&self) { unsafe { ResetEvent(self.0); } }
}
impl Drop for Signal {
    fn drop(&mut self) { unsafe { CloseHandle(self.0); } }
}
