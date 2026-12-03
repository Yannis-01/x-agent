use crate::file_system;
use agent_runtime_activity::DetachedWrites;
use configuration_and_feature_flags_contracts::FileSystemProfile;
use cordis_plugin_sdk::{GenerationCancellation, Plugin, PluginRunContext, Service};
use core_contracts::CancellationToken;
use fs_contracts::services::{FileStore, FileSystemService, FsFuture};
use fs_contracts::{
    FsError, FsErrorCode, FsStat, FsTarget, FsTextRead, FsWriteIntent, FsWriteOutcome,
};
use std::{
    convert::Infallible,
    io,
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};
use tracing::Instrument;

/// Startup configuration for the local filesystem provider.
#[derive(Clone, Debug)]
pub struct FileSystemConfig {
    /// Default directory for relative paths.
    pub cwd: PathBuf,
    /// Maximum size of a text read or write, in bytes.
    pub max_text_bytes: usize,
}

impl FileSystemConfig {
    /// Uses the Core Profile's default text limit.
    pub fn new(cwd: impl Into<PathBuf>) -> Self {
        Self {
            cwd: cwd.into(),
            max_text_bytes: FileSystemProfile::default().max_text_bytes,
        }
    }
}

/// Publishes the local file provider for one Cordis generation.
pub struct FileSystemPlugin;

impl Plugin for FileSystemPlugin {
    type Config = FileSystemConfig;
    type Input = FileSystemConfig;
    type PrepareError = io::Error;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        FileSystemService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, io::Error> {
        if !config.cwd.is_absolute() || !config.cwd.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "fs cwd must be an existing absolute directory",
            ));
        }
        if !(1..isize::MAX as usize).contains(&config.max_text_bytes) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid fs text byte limit",
            ));
        }
        Ok(config)
    }

    async fn apply(&self, ctx: PluginRunContext, config: &Self::Input) -> Result<(), io::Error> {
        let activity = DetachedWrites::default();
        let retiring = activity.clone();
        ctx.defer("drain filesystem operations", move || async move {
            retiring.close_and_drain().await;
            Ok::<_, Infallible>(())
        })
        .map_err(io::Error::other)?;
        ctx.provide(Arc::new(FileSystemService::new(ManagedFileSystem {
            config: config.clone(),
            io: OperationScope {
                activity,
                generation: ctx.cancellation(),
                metrics: file_system::FsMetrics::new(),
            },
            locks: file_system::TargetLocks::default(),
        })))
        .map_err(io::Error::other)?;
        Ok(())
    }
}

struct ManagedFileSystem {
    config: FileSystemConfig,
    io: OperationScope,
    locks: file_system::TargetLocks,
}

struct OperationScope {
    activity: DetachedWrites,
    generation: GenerationCancellation,
    metrics: file_system::FsMetrics,
}

impl OperationScope {
    async fn run<T: Send + 'static>(
        &self,
        op: &'static str,
        signal: &CancellationToken,
        operation: impl FnOnce(CancellationToken) -> Result<T, FsError> + Send + 'static,
    ) -> Result<T, FsError> {
        let start = Instant::now();
        let span = tracing::debug_span!(
            target: "codeagent_observability",
            "codeagent.fs",
            op,
            outcome = tracing::field::Empty,
        );
        let result = self
            .dispatch(signal, operation)
            .instrument(span.clone())
            .await;
        let error = result.as_ref().err();
        span.record("outcome", error.map_or("ok", |error| error.code.as_str()));
        self.metrics.operation(op, start.elapsed(), error);
        result
    }

    async fn dispatch<T: Send + 'static>(
        &self,
        signal: &CancellationToken,
        operation: impl FnOnce(CancellationToken) -> Result<T, FsError> + Send + 'static,
    ) -> Result<T, FsError> {
        file_system::check_cancelled(signal)?;
        let permit = self
            .activity
            .admit()
            .filter(|_| !self.generation.is_cancelled())
            .ok_or_else(|| {
                FsError::new(FsErrorCode::Unavailable, "filesystem provider is retired")
            })?;
        let signal = signal.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            file_system::check_cancelled(&signal)?;
            operation(signal)
        })
        .await
        .map_err(|error| {
            FsError::with_cause(
                FsErrorCode::IoError,
                "filesystem operation did not finish",
                error,
            )
        })?
    }
}

impl FileStore for ManagedFileSystem {
    fn resolve<'a>(
        &'a self,
        path: &'a Path,
        cwd: Option<&'a Path>,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsTarget> {
        let path = path.to_owned();
        let cwd = cwd.unwrap_or(&self.config.cwd).to_owned();
        Box::pin(self.io.run("resolve", signal, move |_| {
            file_system::resolve(&path, &cwd)
        }))
    }

    fn stat<'a>(
        &'a self,
        target: &'a FsTarget,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, Option<FsStat>> {
        let target = target.clone();
        Box::pin(
            self.io
                .run("stat", signal, move |_| file_system::stat(&target)),
        )
    }

    fn read_text<'a>(
        &'a self,
        target: &'a FsTarget,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsTextRead> {
        let target = target.clone();
        let limit = self.config.max_text_bytes;
        Box::pin(self.io.run("read_text", signal, move |signal| {
            file_system::read_text(&target, limit, &signal)
        }))
    }

    fn read_bytes<'a>(
        &'a self,
        target: &'a FsTarget,
        max_bytes: u64,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, Vec<u8>> {
        let target = target.clone();
        Box::pin(self.io.run("read_bytes", signal, move |signal| {
            file_system::read_bytes(&target, max_bytes, &signal)
        }))
    }

    fn write_text<'a>(
        &'a self,
        target: &'a FsTarget,
        content: &'a str,
        intent: FsWriteIntent,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsWriteOutcome> {
        Box::pin(async move {
            file_system::check_cancelled(signal)?;
            if content.len() > self.config.max_text_bytes {
                return Err(file_system::too_large(self.config.max_text_bytes));
            }
            let waiting = Instant::now();
            let lock = self.locks.acquire(target.key(), signal).await?;
            self.io.metrics.lock_wait(waiting.elapsed());
            let target = target.clone();
            let mut text = String::new();
            text.try_reserve_exact(content.len()).map_err(|error| {
                FsError::with_cause(FsErrorCode::TooLarge, "cannot allocate write buffer", error)
            })?;
            text.push_str(content);
            self.io
                .run("write_text", signal, move |signal| {
                    let _lock = lock;
                    file_system::write_text(&target, &text, &intent, &signal)
                })
                .await
        })
    }
}
