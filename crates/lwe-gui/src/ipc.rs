//! Background IPC worker.
//!
//! The GUI never blocks the UI thread on the daemon: requests are sent over a
//! channel to one worker thread that owns a small Tokio runtime, and replies
//! come back through a second channel that the app drains once per frame.
//! Requests are handled one at a time, which is plenty for a settings window
//! and keeps the daemon side simple.

use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

use lwe_core::ipc::{Command as IpcCommand, Payload, Request, transport};

/// How long to wait for a daemon reply before reporting a timeout. The CLI
/// gives up on a dead socket immediately; a stuck daemon should not freeze
/// the queue either.
const CALL_TIMEOUT: Duration = Duration::from_secs(10);

/// What a reply is for, so the app can route it without inspecting every
/// payload variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallKind {
    /// A periodic or user-triggered status refresh.
    Status,
    /// The monitor list.
    Monitors,
    /// Effective wallpaper assignments (`GetWallpaper`).
    Assignments,
    /// Library folders (`LibraryList` / `LibraryScan`).
    Library,
    /// The config file path.
    ConfigPath,
    /// A state-changing command; the reply text goes to the notice bar.
    Action,
}

/// A request queued for the worker.
#[derive(Debug, Clone)]
pub struct Call {
    pub kind: CallKind,
    pub command: IpcCommand,
}

/// The outcome of one call.
pub struct Reply {
    pub kind: CallKind,
    pub result: Result<Option<Payload>, String>,
}

/// Handle to the worker thread.
pub struct IpcClient {
    requests: Sender<Call>,
    replies: Receiver<Reply>,
}

impl IpcClient {
    /// Start the worker thread. It lives for the rest of the process; the
    /// channel closes when the app (and its handle) is dropped.
    pub fn spawn() -> Self {
        let (request_tx, request_rx) = mpsc::channel::<Call>();
        let (reply_tx, reply_rx) = mpsc::channel::<Reply>();

        let spawned = std::thread::Builder::new()
            .name("lwe-gui-ipc".to_owned())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(error) => {
                        let _ = reply_tx.send(Reply {
                            kind: CallKind::Status,
                            result: Err(format!("cannot start the IPC runtime: {error}")),
                        });
                        return;
                    }
                };
                runtime.block_on(async move {
                    while let Ok(call) = request_rx.recv() {
                        let request = Request {
                            id: 1,
                            command: call.command,
                        };
                        let result =
                            match tokio::time::timeout(CALL_TIMEOUT, transport::call(&request))
                                .await
                            {
                                Ok(Ok(response)) if response.ok => Ok(response.payload),
                                Ok(Ok(response)) => Err(response
                                    .error
                                    .unwrap_or_else(|| "the daemon returned an error".to_owned())),
                                Ok(Err(error)) => Err(error.to_string()),
                                Err(_) => Err(format!(
                                    "the daemon did not answer within {} s",
                                    CALL_TIMEOUT.as_secs()
                                )),
                            };
                        if reply_tx
                            .send(Reply {
                                kind: call.kind,
                                result,
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                });
            });

        if let Err(error) = spawned {
            // Without the worker nothing works; report it through a channel
            // that already holds the message so the UI shows the error on its
            // first poll instead of panicking.
            let (reply_tx, reply_rx) = mpsc::channel();
            let _ = reply_tx.send(Reply {
                kind: CallKind::Status,
                result: Err(format!("cannot start the IPC worker thread: {error}")),
            });
            drop(reply_tx);
            return Self {
                requests: request_tx,
                replies: reply_rx,
            };
        }

        Self {
            requests: request_tx,
            replies: reply_rx,
        }
    }

    /// Queue a request. Ignored if the worker has stopped.
    pub fn send(&self, kind: CallKind, command: IpcCommand) {
        let _ = self.requests.send(Call { kind, command });
    }

    /// Take the next finished reply, if any.
    pub fn try_recv(&self) -> Option<Reply> {
        self.replies.try_recv().ok()
    }
}

/// Send a ping and wait for the answer, used once at startup to decide whether
/// the daemon has to be launched.
pub fn ping_blocking() -> bool {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(_) => return false,
    };
    let request = Request {
        id: 1,
        command: IpcCommand::Ping,
    };
    runtime.block_on(async {
        matches!(
            tokio::time::timeout(Duration::from_secs(2), transport::call(&request)).await,
            Ok(Ok(response)) if response.ok
        )
    })
}
