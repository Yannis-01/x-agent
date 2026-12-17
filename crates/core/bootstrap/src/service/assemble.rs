//! Public assembly entry and its running handle.

use std::{io, net::SocketAddr};

use core_bootstrap_runtime::{
    AssemblyPlanError, AssemblyRequest, LocalService, ServingMode, ShutdownError, ShutdownReason,
    shutdown_outcome,
};
use core_runtime_services::shutdown::{ShutdownControl, shutdown_channel};
use tokio::sync::oneshot;

#[derive(Debug, thiserror::Error)]
pub enum AssembleError {
    #[error("invalid core assembly plan: {0}")]
    Plan(#[source] AssemblyPlanError),
    #[error("invalid core startup input: {0}")]
    Input(#[source] io::Error),
    #[error("core failed to open: {0}")]
    Open(#[source] io::Error),
    #[error("core failed before readiness: {0}")]
    Readiness(#[source] io::Error),
    #[error("core driver exited before readiness: {0}")]
    DriverExited(#[from] tokio::task::JoinError),
}

/// Owns the running core's shutdown control. Dropping it requests shutdown.
pub struct RunningCore {
    address: SocketAddr,
    shutdown: ShutdownControl,
}

impl RunningCore {
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        Ok(self.address)
    }

    /// Observe the driver's terminal result without requesting shutdown.
    pub async fn wait(&self) -> Result<(), ShutdownError> {
        self.shutdown.outcome().await
    }

    /// Wait for the shared driver to finish. The first shutdown request wins.
    pub async fn shutdown(&self, reason: ShutdownReason) -> Result<(), ShutdownError> {
        self.shutdown.shutdown(reason).await
    }
}

/// Assemble the local core and return when its serving path reaches readiness.
///
/// ```no_run
/// # async fn start(dir: std::path::PathBuf) -> Result<(), Box<dyn std::error::Error>> {
/// use core_bootstrap::{AssemblyRequest, ShutdownReason, assemble};
/// let core = assemble(AssemblyRequest::new(dir, "127.0.0.1:0".parse()?, "local-test-token")).await?;
/// core.shutdown(ShutdownReason::Requested).await?;
/// # Ok(())
/// # }
/// ```
pub async fn assemble(request: AssemblyRequest) -> Result<RunningCore, AssembleError> {
    let mode = if request.uses_settings_models() {
        ServingMode::Cli {
            custom_models: None,
            loopback: None,
            acp_host: false,
        }
    } else {
        ServingMode::Product
    };
    let mut service = request
        .open(async |_: &mut LocalService| Ok(()), |_| Ok(()))
        .await
        .map_err(|error| {
            if error
                .get_ref()
                .is_some_and(|source| source.is::<AssemblyPlanError>())
            {
                AssembleError::Plan(
                    *error
                        .into_inner()
                        .expect("typed plan error is present")
                        .downcast::<AssemblyPlanError>()
                        .expect("typed plan error was checked"),
                )
            } else if error.kind() == io::ErrorKind::InvalidInput {
                AssembleError::Input(error)
            } else {
                AssembleError::Open(error)
            }
        })?;
    let address = service.local_addr().map_err(AssembleError::Open)?;
    let readiness = service.take_assembly_readiness();
    let (shutdown, mut driver) = shutdown_channel();
    let serving = tokio::spawn(async move {
        let (stop, stopped) = oneshot::channel();
        let mut serving = Box::pin(service.drive_serving(mode, async move {
            let _ = stopped.await;
        }));
        let result = tokio::select! {
            result = &mut serving => result,
            reason = driver.requested() => {
                tracing::debug!(?reason, "Core shutdown requested");
                let _ = stop.send(());
                serving.await
            }
        };
        driver.finish(
            result
                .as_ref()
                .map(|_| ())
                .map_err(shutdown_outcome),
        );
        result
    });
    // The handle is the only request sender. Cancelling this wait closes the
    // request channel, waking the driver and preserving the serving cleanup path.
    if readiness.await.is_err() {
        return Err(AssembleError::Readiness(
            serving
                .await?
                .err()
                .unwrap_or_else(|| io::Error::other("core stopped before publishing readiness")),
        ));
    }
    Ok(RunningCore { address, shutdown })
}
