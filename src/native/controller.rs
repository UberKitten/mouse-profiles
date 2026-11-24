use super::{input, signal::Signal};
use std::{
    mem::size_of,
    sync::{
        Arc,
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError, TrySendError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{HWND, WAIT_FAILED, WAIT_OBJECT_0},
    System::Threading::INFINITE,
    UI::{
        Shell::{NIF_INFO, NIF_TIP, NIIF_WARNING, NIM_MODIFY, NOTIFYICONDATAW, Shell_NotifyIconW},
        WindowsAndMessaging::{
            MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PostMessageW, QS_ALLINPUT, WM_APP,
        },
    },
};

const WAKE_MESSAGE: u32 = WM_APP + 45;
const POLL_INTERVAL: Duration = Duration::from_millis(500);

pub(super) struct Snapshot {
    pub process: Option<String>,
    pub accessible: bool,
}

#[expect(clippy::large_enum_variant, reason = "A four-slot fixed mailbox avoids per-update allocation on the hook thread")]
enum Command {
    Tooltip([u16; 128]),
    Warning,
}

// Also signals on unwinding, so shutdown cannot wait forever after a worker panic.
struct Completion {
    signal: Arc<Signal>,
    hwnd: usize,
}
impl Drop for Completion {
    fn drop(&mut self) {
        self.signal.set();
        unsafe {
            PostMessageW(self.hwnd as HWND, WAKE_MESSAGE, 0, 0);
        }
    }
}

pub(super) struct Controller {
    commands: Option<SyncSender<Command>>,
    snapshots: Receiver<Snapshot>,
    completion: Arc<Signal>,
    thread: Option<JoinHandle<()>>,
}
impl Controller {
    pub(super) fn start(hwnd: HWND, desktop: Option<[u16; 256]>) -> Result<Self, String> {
        let completion = Signal::new()?;
        let finished = Completion {
            signal: Arc::clone(&completion),
            hwnd: hwnd as usize,
        };
        let (commands, incoming) = mpsc::sync_channel(4);
        let (outgoing, snapshots) = mpsc::sync_channel(1);
        let owner = hwnd as usize;
        let thread = thread::Builder::new()
            .name("mouse-profiles-controller".into())
            .spawn(move || {
                let _finished = finished;
                run(owner, desktop, incoming, outgoing);
            })
            .map_err(|error| format!("Starting native controller: {error}"))?;
        Ok(Self {
            commands: Some(commands),
            snapshots,
            completion,
            thread: Some(thread),
        })
    }

    pub(super) fn try_snapshot(&self) -> Result<Option<Snapshot>, String> {
        match self.snapshots.try_recv() {
            Ok(snapshot) => Ok(Some(snapshot)),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => Err("Native controller disconnected".into()),
        }
    }

    pub(super) fn try_tooltip(&self, tip: [u16; 128]) -> Result<bool, String> {
        self.try_command(Command::Tooltip(tip))
    }

    pub(super) fn try_warning(&self) -> Result<bool, String> {
        self.try_command(Command::Warning)
    }

    fn try_command(&self, command: Command) -> Result<bool, String> {
        let Some(commands) = &self.commands else {
            return Err("Native controller disconnected".into());
        };
        match commands.try_send(command) {
            Ok(()) => Ok(true),
            Err(TrySendError::Full(_)) => Ok(false),
            Err(TrySendError::Disconnected(_)) => Err("Native controller disconnected".into()),
        }
    }
}

fn run(
    owner: usize,
    desktop: Option<[u16; 256]>,
    commands: Receiver<Command>,
    snapshots: SyncSender<Snapshot>,
) {
    let mut poll = Instant::now();
    // One local replacement retains the latest poll if the single snapshot slot
    // is occupied. Neither a stalled pump nor blocked Shell work can grow it.
    let mut pending = None;
    loop {
        if Instant::now() >= poll {
            pending = Some(Snapshot {
                process: input::foreground_process(),
                accessible: input::desktop_accessible(&desktop),
            });
            poll = Instant::now() + POLL_INTERVAL;
        }
        if let Some(snapshot) = pending.take() {
            match snapshots.try_send(snapshot) {
                Ok(()) => unsafe {
                    PostMessageW(owner as HWND, WAKE_MESSAGE, 0, 0);
                },
                Err(TrySendError::Full(snapshot)) => pending = Some(snapshot),
                Err(TrySendError::Disconnected(_)) => break,
            }
        }
        match commands.recv_timeout(poll.saturating_duration_since(Instant::now())) {
            Ok(command) => {
                let mut data = NOTIFYICONDATAW {
                    cbSize: size_of::<NOTIFYICONDATAW>() as u32,
                    hWnd: owner as HWND,
                    uID: 1,
                    ..Default::default()
                };
                match command {
                    Command::Tooltip(tip) => {
                        data.uFlags = NIF_TIP;
                        data.szTip = tip;
                    }
                    Command::Warning => {
                        data.uFlags = NIF_INFO;
                        data.dwInfoFlags = NIIF_WARNING;
                        input::copy_wide(&mut data.szInfoTitle, "Mouse input rate warning");
                        input::copy_wide(
                            &mut data.szInfo,
                            "More than 500 mapped activations in 1000 ms.",
                        );
                    }
                }
                unsafe {
                    Shell_NotifyIconW(NIM_MODIFY, &data);
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
}

impl Drop for Controller {
    fn drop(&mut self) {
        // The caller removes its hooks first, but sent/internal window messages
        // still need dispatch while Shell or a desktop query finishes.
        drop(self.commands.take());
        let Some(thread) = self.thread.take() else {
            return;
        };
        let handle = self.completion.handle();
        while !thread.is_finished() {
            let result = unsafe {
                MsgWaitForMultipleObjectsEx(
                    1,
                    &handle,
                    INFINITE,
                    QS_ALLINPUT,
                    MWMO_INPUTAVAILABLE,
                )
            };
            if result == WAIT_OBJECT_0 {
                break;
            }
            if !super::dispatch_one() && result == WAIT_FAILED {
                thread::yield_now();
            }
        }
        let _ = thread.join();
    }
}
