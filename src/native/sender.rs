//! Exactly one ordered native insertion is in flight. Its caller dispatches
//! hook work while Windows is busy; callbacks never wait on this worker.
use super::{input, signal::Signal};
use crate::Output;
use std::{sync::{Arc, atomic::{AtomicU64, Ordering}, mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError}}, thread::{self, JoinHandle}};
use windows_sys::Win32::{Foundation::*, UI::{Input::KeyboardAndMouse::INPUT, WindowsAndMessaging::*}};

#[derive(Clone, Copy)]
pub(super) struct Fence {
    pub sequence: u64,
    /// Some means a wheel request: its originating window must still exist
    /// and be foreground. Game cycles deliberately have no foreground fence.
    pub wheel_window: Option<Option<u64>>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Outcome { Inserted, Failed, Cancelled }
pub(super) struct Completion {
    pub outcome: Outcome,
    pub finished_at: u64,
    pub accessible: bool,
}
struct Batch { inputs: [INPUT; 2], count: usize, capture: Option<usize>, fence: Fence }
fn permitted(fence: Fence, live: u64, foreground: u64) -> bool {
    live == fence.sequence && match fence.wheel_window {
        Some(Some(window)) => window == foreground,
        Some(None) => false,
        None => true,
    }
}
pub(super) struct InputSender {
    jobs: Option<SyncSender<Batch>>,
    results: Receiver<Completion>,
    completed: Arc<Signal>,
    thread: Option<JoinHandle<()>>,
}
struct Finished(Arc<Signal>);
impl Drop for Finished { fn drop(&mut self) { self.0.set(); } }
impl InputSender {
    pub(super) fn start(desktop: Option<[u16; 256]>, permit: Arc<AtomicU64>) -> Result<Self, String> {
        Self::with_backend(move |batch| {
            // These queries and insertion may block. No hook is installed on
            // this worker; the delivery thread continues dispatching callbacks.
            let accessible = input::desktop_accessible(&desktop);
            let foreground = if batch.fence.wheel_window.is_some() {
                (unsafe { GetForegroundWindow() }) as usize as u64
            } else { 0 };
            let outcome = if !accessible {
                Outcome::Failed
            } else if !permitted(batch.fence, permit.load(Ordering::Acquire), foreground) {
                Outcome::Cancelled
            } else if input::send(&batch.inputs[..batch.count], batch.capture.map(|hwnd| hwnd as HWND)).is_ok() {
                Outcome::Inserted
            } else {
                Outcome::Failed
            };
            Completion { outcome, finished_at: input::now(), accessible }
        })
    }
    fn with_backend(mut backend: impl FnMut(Batch) -> Completion + Send + 'static) -> Result<Self, String> {
        let (jobs, incoming) = mpsc::sync_channel(1);
        let (finished, results) = mpsc::sync_channel(1);
        let completed = Signal::new()?;
        let signal = Arc::clone(&completed);
        let thread = thread::Builder::new().name("mouse-input-sender".into()).spawn(move || {
            let _finished = Finished(Arc::clone(&signal));
            while let Ok(batch) = incoming.recv() {
                let result = backend(batch);
                if finished.send(result).is_err() { break; }
                signal.set();
            }
        }).map_err(|error| format!("Starting native input sender: {error}"))?;
        Ok(Self { jobs: Some(jobs), results, completed, thread: Some(thread) })
    }
    pub(super) fn emit(&mut self, output: &Output, capture: Option<HWND>, fence: Fence, mut pump: impl FnMut() -> bool) -> Result<Completion, String> {
        let Ok((inputs, count)) = input::encode(output) else {
            return Ok(Completion { outcome: Outcome::Failed, finished_at: input::now(), accessible: true });
        };
        self.completed.reset();
        let batch = Batch { inputs, count, capture: capture.map(|hwnd| hwnd as usize), fence };
        match self.jobs.as_ref().expect("live input sender").try_send(batch) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => return Err("Native input sender already has an insertion in flight".into()),
            Err(TrySendError::Disconnected(_)) => return Err("Native input sender exited".into()),
        }
        loop {
            match self.results.try_recv() {
                Ok(result) => return Ok(result),
                Err(TryRecvError::Disconnected) => return Err("Native input sender exited before completion".into()),
                Err(TryRecvError::Empty) => {}
            }
            if !pump() {
                let handle = self.completed.handle();
                // A bounded idle wake also checks owner exit/observer liveness
                // if a Windows query remains pending without input messages.
                let result = unsafe { MsgWaitForMultipleObjectsEx(1, &handle, 50, QS_ALLINPUT, MWMO_INPUTAVAILABLE) };
                if result == WAIT_FAILED { return Err(input::error("Waiting for native input completion")); }
            }
        }
    }
}
impl Drop for InputSender {
    fn drop(&mut self) {
        // Session removes its hooks before this join, including error cleanup.
        drop(self.jobs.take());
        if let Some(thread) = self.thread.take() { let _ = thread.join(); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Direction;
    use std::sync::atomic::{AtomicBool, AtomicU32};
    use windows_sys::Win32::System::Threading::{GetCurrentThreadId, WaitForSingleObject};
    #[test]
    fn stalled_sender_does_not_stop_message_dispatch_or_insert_cancelled_scroll() {
        let entered = Signal::new().unwrap();
        let release = Signal::new().unwrap();
        let permit = Arc::new(AtomicU64::new(7));
        let sender_tid = Arc::new(AtomicU32::new(0));
        let inserted = Arc::new(AtomicBool::new(false));
        let (e, r, gate, tid, sent) = (Arc::clone(&entered), Arc::clone(&release), Arc::clone(&permit), Arc::clone(&sender_tid), Arc::clone(&inserted));
        let mut sender = InputSender::with_backend(move |batch| {
            tid.store(unsafe { GetCurrentThreadId() }, Ordering::Relaxed);
            e.set();
            assert_eq!(unsafe { WaitForSingleObject(r.handle(), 2000) }, WAIT_OBJECT_0);
            let allowed = permitted(batch.fence, gate.load(Ordering::Acquire), 42);
            sent.store(allowed, Ordering::Relaxed);
            Completion { outcome: if allowed { Outcome::Inserted } else { Outcome::Cancelled }, finished_at: input::now(), accessible: true }
        }).unwrap();
        let main_tid = unsafe { GetCurrentThreadId() };
        let mut message = MSG::default();
        unsafe { PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, PM_NOREMOVE); }
        let notifier = thread::spawn(move || {
            assert_eq!(unsafe { WaitForSingleObject(entered.handle(), 2000) }, WAIT_OBJECT_0);
            assert_ne!(unsafe { PostThreadMessageW(main_tid, WM_APP + 90, 0, 0) }, 0);
        });
        let mut progressed = false;
        let result = sender.emit(&Output::Wheel { direction: Direction::Down, power: 8 }, None,
            Fence { sequence: 7, wheel_window: Some(Some(42)) }, || {
                let mut message = MSG::default();
                let ready = unsafe { PeekMessageW(&mut message, std::ptr::null_mut(), WM_APP + 90, WM_APP + 90, PM_REMOVE) } != 0;
                if ready { progressed = true; permit.store(0, Ordering::Release); release.set(); }
                ready
            }).unwrap();
        notifier.join().unwrap();
        assert!(progressed);
        assert_ne!(sender_tid.load(Ordering::Relaxed), main_tid);
        assert_eq!(result.outcome, Outcome::Cancelled);
        assert!(!inserted.load(Ordering::Relaxed));
    }
    #[test]
    fn queued_wheel_is_fenced_but_started_game_output_can_follow_focus() {
        assert!(permitted(Fence { sequence: 9, wheel_window: Some(Some(42)) }, 9, 42));
        assert!(!permitted(Fence { sequence: 9, wheel_window: Some(Some(42)) }, 9, 43));
        assert!(!permitted(Fence { sequence: 9, wheel_window: Some(None) }, 9, 0));
        assert!(!permitted(Fence { sequence: 9, wheel_window: None }, 10, 42));
        assert!(permitted(Fence { sequence: 9, wheel_window: None }, 9, 43));
    }
}
