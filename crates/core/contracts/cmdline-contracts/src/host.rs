use std::sync::{Arc, Mutex};

use cordis_plugin_sdk::Service;
use tokio::sync::{oneshot, watch};

/// A request to end the process through its host.
pub struct AppExit(Mutex<Option<oneshot::Sender<u8>>>);

impl AppExit {
    /// Create the service and its host-owned receiver.
    pub fn channel() -> (Arc<Self>, oneshot::Receiver<u8>) {
        let (send, receive) = oneshot::channel();
        (Arc::new(Self(Mutex::new(Some(send)))), receive)
    }

    /// Send the first exit code and report whether delivery succeeded.
    pub fn request(&self, code: u8) -> bool {
        let sender = self
            .0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        sender.is_some_and(|sender| sender.send(code).is_ok())
    }
}

impl Service for AppExit {
    const NAME: &'static str = "cmdline.exit";
}

/// The current status of application assembly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadyStatus {
    /// Plugins are starting.
    Starting,
    /// Plugins have completed assembly.
    Ready,
    /// Assembly failed.
    Failed,
    /// The host is closing.
    Closing,
}

/// Read-only view of application readiness.
pub struct AppReady(watch::Receiver<ReadyStatus>);

impl AppReady {
    /// Return the current application status.
    pub fn status(&self) -> ReadyStatus {
        *self.0.borrow()
    }

    /// Wait until assembly succeeds, fails, or is closed.
    pub async fn wait(&self) -> ReadyStatus {
        let mut receiver = self.0.clone();
        loop {
            let status = *receiver.borrow_and_update();
            if status != ReadyStatus::Starting {
                return status;
            }
            if receiver.changed().await.is_err() {
                return ReadyStatus::Closing;
            }
        }
    }
}

impl Service for AppReady {
    const NAME: &'static str = "cmdline.ready";
}

/// Host-owned authority to change the readiness state.
pub struct ReadyController(watch::Sender<ReadyStatus>);

impl ReadyController {
    /// Create the controller and a read-only service.
    pub fn channel() -> (Self, Arc<AppReady>) {
        let (send, receive) = watch::channel(ReadyStatus::Starting);
        (Self(send), Arc::new(AppReady(receive)))
    }

    /// Commit successful application assembly once.
    pub fn commit(&self) -> bool {
        self.finish_startup(ReadyStatus::Ready)
    }

    /// Report a failure during startup.
    pub fn fail(&self) -> bool {
        self.finish_startup(ReadyStatus::Failed)
    }

    /// Signal that the host is entering cleanup.
    pub fn close(&self) {
        self.0.send_if_modified(|status| {
            if matches!(status, ReadyStatus::Failed | ReadyStatus::Closing) {
                return false;
            }
            *status = ReadyStatus::Closing;
            true
        });
    }

    fn finish_startup(&self, outcome: ReadyStatus) -> bool {
        self.0.send_if_modified(|status| {
            if *status != ReadyStatus::Starting {
                return false;
            }
            *status = outcome;
            true
        })
    }
}
