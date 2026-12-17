//! Process shutdown contract shared by the assembly handle and its driver.

use tokio::sync::watch;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ShutdownReason {
    Requested,
    Maintenance,
    StartupCancelled,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LifecyclePhase {
    WorkerStartup,
    Recovery,
    Readiness,
    StopAdmission,
    Drain,
    Retire,
    FinalizeStorage,
    ReleaseInstance,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ShutdownError {
    #[error("shutdown drain timed out")]
    DrainTimedOut,
    #[error("shutdown failed during {0:?}")]
    Failed(LifecyclePhase),
    #[error("shutdown driver exited before publishing completion")]
    DriverExited,
}

#[derive(Clone)]
pub struct ShutdownControl {
    request: watch::Sender<Option<ShutdownReason>>,
    outcome: watch::Receiver<Option<Result<(), ShutdownError>>>,
}

/// The sole driver endpoint. Dropping it wakes all waiters with `DriverExited`.
pub struct ShutdownDriver {
    request: watch::Receiver<Option<ShutdownReason>>,
    outcome: watch::Sender<Option<Result<(), ShutdownError>>>,
}

pub fn shutdown_channel() -> (ShutdownControl, ShutdownDriver) {
    let (request, requests) = watch::channel(None);
    let (completion, outcome) = watch::channel(None);
    (
        ShutdownControl { request, outcome },
        ShutdownDriver {
            request: requests,
            outcome: completion,
        },
    )
}

impl ShutdownControl {
    /// Preserve the first request even when the caller stops awaiting completion.
    pub fn request(&self, reason: ShutdownReason) {
        self.request.send_if_modified(|request| {
            if request.is_some() {
                return false;
            }
            *request = Some(reason);
            true
        });
    }

    pub async fn shutdown(&self, reason: ShutdownReason) -> Result<(), ShutdownError> {
        self.request(reason);
        self.outcome().await
    }

    pub async fn outcome(&self) -> Result<(), ShutdownError> {
        let mut outcome = self.outcome.clone();
        match outcome.wait_for(Option::is_some).await {
            Ok(outcome) => outcome.unwrap_or(Err(ShutdownError::DriverExited)),
            Err(_) => Err(ShutdownError::DriverExited),
        }
    }
}

impl ShutdownDriver {
    /// Absence means every caller dropped its handle before making a request.
    pub async fn requested(&mut self) -> Option<ShutdownReason> {
        self.request
            .wait_for(Option::is_some)
            .await
            .ok()
            .and_then(|reason| *reason)
    }

    /// Publish only after cleanup, including release of the instance lock.
    pub fn finish(self, outcome: Result<(), ShutdownError>) {
        self.outcome.send_replace(Some(outcome));
    }
}
