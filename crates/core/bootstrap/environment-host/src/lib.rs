//! Composition root for commands that run before a full Core service exists.
//! This crate deliberately has no environment read or write API.
use codeagent_plugin_environment_management::{Activation, EnvironmentManagementPlugin, Factory};
use cordis_plugin_sdk::Runtime;
use std::{
    future::poll_fn,
    io,
    panic::{AssertUnwindSafe, catch_unwind, resume_unwind},
    pin::pin,
    task::Poll,
};

struct Host(Activation);

impl Host {
    async fn mount() -> io::Result<Self> {
        let runtime = Runtime::new(tokio::runtime::Handle::current());
        let context = runtime.context();
        let host = Self(
            Factory
                .activate(
                    &context,
                    EnvironmentManagementPlugin,
                    EnvironmentManagementPlugin::process_config(),
                )
                .await?,
        );
        if let Err(error) = EnvironmentManagementPlugin::ensure_ready(&context).await {
            host.close().await?;
            return Err(error);
        }
        Ok(host)
    }

    async fn close(self) -> io::Result<()> {
        let report = self.0.fiber().dispose().await.map_err(io::Error::other)?;
        if !report.cleanup_failures.is_empty() {
            return Err(io::Error::other("environment plugin cleanup failed"));
        }
        Ok(())
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        // Cancellation can drop the future during readiness, work, or shutdown.
        // Cordis owns the driver and completes disposal on the caller's executor.
        if self.0.fiber().dispose_report().is_none() {
            self.0.fiber().request_dispose();
        }
    }
}

fn finish<T>(work: std::thread::Result<io::Result<T>>, cleanup: io::Result<()>) -> io::Result<T> {
    match work {
        Err(panic) => resume_unwind(panic),
        Ok(Err(error)) => Err(error),
        Ok(Ok(value)) => cleanup.map(|()| value),
    }
}

/// Install environment services before evaluating any business configuration.
pub async fn with_environment<T>(work: impl Future<Output = io::Result<T>>) -> io::Result<T> {
    let host = Host::mount().await?;
    // Drain before propagating a panic, even when the outer runtime is about to exit.
    let result = {
        let mut work = pin!(work);
        poll_fn(
            |cx| match catch_unwind(AssertUnwindSafe(|| work.as_mut().poll(cx))) {
                Ok(poll) => poll.map(Ok),
                Err(panic) => Poll::Ready(Err(panic)),
            },
        )
        .await
    };
    finish(result, host.close().await)
}

/// Used by the two standalone update binaries. Their synchronous work may
/// create its own Tokio runtime, so do not run it inside a block_on call.
pub fn run<T>(work: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    let executor = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let host = executor.block_on(Host::mount())?;
    let result = catch_unwind(AssertUnwindSafe(work));
    finish(result, executor.block_on(host.close()))
}

/// Unit and integration test binaries can call configuration constructors without
/// the product entry point. Keep one host for that test binary, never a fallback
/// in the provider. A separate thread avoids nesting an existing Tokio executor.
#[cfg(feature = "test-support")]
pub fn ensure_test_host() {
    static HOST: std::sync::OnceLock<(tokio::runtime::Runtime, Host)> = std::sync::OnceLock::new();
    HOST.get_or_init(|| {
        std::thread::spawn(|| {
            let executor = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let host = executor
                .block_on(Host::mount())
                .expect("test environment registration");
            (executor, host)
        })
        .join()
        .expect("start test environment host")
    });
}
