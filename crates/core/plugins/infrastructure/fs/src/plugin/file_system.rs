use crate::file_system;
use agent_runtime_activity::DetachedWrites;
use configuration_and_feature_flags_contracts::FileSystemProfile;
use cordis_plugin_sdk::{GenerationCancellation, Plugin, PluginRunContext, Service};
use core_contracts::CancellationToken;
use fs_contracts::services::{FileStore, FileSystemService, FsFuture};
use fs_contracts::{
    FsDeleteOutcome, FsEditOutcome, FsEditRequest, FsMoveOptions, FsMoveOutcome, FsMutationGuard,
    FsPatchHunk,
};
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
    /// Byte limit for whole-text reads and the working text of edits, patches and moves.
    pub max_text_bytes: usize,
    /// Exclusive byte limit for optional before-images in mutation receipts.
    pub diff_basis_max_bytes: usize,
}

impl FileSystemConfig {
    /// Uses the Core Profile's default text limit.
    pub fn new(cwd: impl Into<PathBuf>) -> Self {
        Self {
            cwd: cwd.into(),
            max_text_bytes: FileSystemProfile::default().max_text_bytes,
            diff_basis_max_bytes: FileSystemProfile::default().diff_basis_max_bytes,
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
        if !(1..isize::MAX as usize).contains(&config.diff_basis_max_bytes) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid fs diff basis byte limit",
            ));
        }
        Ok(config)
    }

    async fn apply(&self, ctx: PluginRunContext, config: &Self::Input) -> Result<(), io::Error> {
        let activity = DetachedWrites::default();
        let retiring = activity.clone();
        let shutdown = CancellationToken::new();
        let stop_resources = shutdown.clone();
        ctx.defer("drain filesystem operations", move || async move {
            stop_resources.cancel();
            retiring.close_and_drain().await;
            Ok::<_, Infallible>(())
        })
        .map_err(io::Error::other)?;
        ctx.provide(Arc::new(FileSystemService::new(ManagedFileSystem {
            config: config.clone(),
            io: OperationScope {
                activity,
                shutdown,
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
    shutdown: CancellationToken,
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
    fn process_path(&self, target: &FsTarget) -> PathBuf {
        target.key().as_path().to_owned()
    }

    fn process_path_from_host_path(&self, host_path: &Path) -> Option<PathBuf> {
        file_system::queries::host_path(host_path)
    }

    fn file_url(&self, target: &FsTarget) -> Result<fs_contracts::Url, FsError> {
        fs_contracts::Url::from_file_path(target.key().as_path()).map_err(|()| {
            FsError::new(
                FsErrorCode::IoError,
                "target cannot be represented as a file URL",
            )
        })
    }

    fn contains(&self, parent: &FsTarget, child: &FsTarget) -> bool {
        child.key().as_path().starts_with(parent.key().as_path())
    }

    fn lstat<'a>(
        &'a self,
        path: &'a Path,
        cwd: Option<&'a Path>,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, Option<fs_contracts::FsPathStat>> {
        let path = path.to_owned();
        let cwd = cwd.unwrap_or(&self.config.cwd).to_owned();
        Box::pin(self.io.run("lstat", signal, move |signal| {
            let info = file_system::queries::lstat(&path, &cwd)?;
            file_system::check_cancelled(&signal)?;
            Ok(info)
        }))
    }

    fn list_dir<'a>(
        &'a self,
        target: &'a FsTarget,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, Vec<fs_contracts::FsDirEntry>> {
        let target = target.clone();
        Box::pin(self.io.run("list_dir", signal, move |signal| {
            file_system::queries::list_dir(&target, &signal)
        }))
    }

    fn read_byte_range<'a>(
        &'a self,
        target: &'a FsTarget,
        offset: u64,
        length: u64,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, Vec<u8>> {
        let target = target.clone();
        Box::pin(self.io.run("read_byte_range", signal, move |signal| {
            file_system::queries::read_byte_range(&target, offset, length, &signal)
        }))
    }

    fn stream_text<'a>(
        &'a self,
        target: &'a FsTarget,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, fs_contracts::FsTextStream> {
        let target = target.clone();
        let shutdown = self.io.shutdown.clone();
        let activity = self.io.activity.clone();
        Box::pin(self.io.run("stream_text", signal, move |signal| {
            let permit = activity.admit().ok_or_else(|| {
                FsError::new(FsErrorCode::Unavailable, "filesystem provider is retired")
            })?;
            file_system::stream::open(target, signal, shutdown, permit)
        }))
    }

    fn watch<'a>(
        &'a self,
        target: &'a FsTarget,
        changed: fs_contracts::FsWatchCallback,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, fs_contracts::FsWatchHandle> {
        let target = target.clone();
        let shutdown = self.io.shutdown.clone();
        let activity = self.io.activity.clone();
        Box::pin(self.io.run("watch", signal, move |signal| {
            let permit = activity.admit().ok_or_else(|| {
                FsError::new(FsErrorCode::Unavailable, "filesystem provider is retired")
            })?;
            file_system::watch::open(&target, changed, &signal, shutdown, permit)
        }))
    }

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
        self.mutate("write_text", target, None, signal, move || {
            let mut data = String::new();
            data.try_reserve_exact(content.len()).map_err(|e| {
                FsError::with_cause(FsErrorCode::TooLarge, "cannot allocate write buffer", e)
            })?;
            data.push_str(content);
            let file = target.clone();
            let diff_limit = self.config.diff_basis_max_bytes;
            Ok(move |signal| file_system::write_text(&file, data, &intent, diff_limit, &signal))
        })
    }

    fn edit_text<'a>(
        &'a self,
        target: &'a FsTarget,
        edit: &'a FsEditRequest,
        guard: FsMutationGuard,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsEditOutcome> {
        self.mutate("edit_text", target, None, signal, move || {
            let limit = self.config.max_text_bytes;
            let edit = if edit.old_string.len() > limit || edit.new_string.len() > limit {
                Err(FsError::new(
                    FsErrorCode::TooLarge,
                    "edit text exceeds the configured limit",
                ))
            } else {
                Ok(edit.clone())
            };
            let file = target.clone();
            Ok(move |signal| file_system::edit_text(&file, edit, &guard, limit, &signal))
        })
    }

    fn patch_text<'a>(
        &'a self,
        target: &'a FsTarget,
        hunks: &'a [FsPatchHunk],
        guard: FsMutationGuard,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsEditOutcome> {
        self.mutate("patch_text", target, None, signal, move || {
            let file = target.clone();
            let limit = self.config.max_text_bytes;
            let hunks = copy_hunks(hunks, limit);
            Ok(move |signal| file_system::patch_text(&file, hunks, &guard, limit, &signal))
        })
    }

    fn delete_file<'a>(
        &'a self,
        target: &'a FsTarget,
        guard: FsMutationGuard,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsDeleteOutcome> {
        self.mutate("delete_file", target, None, signal, move || {
            let file = target.clone();
            let diff_limit = self.config.diff_basis_max_bytes;
            Ok(move |signal| file_system::delete_file(&file, &guard, diff_limit, &signal))
        })
    }

    fn move_file<'a>(
        &'a self,
        source: &'a FsTarget,
        destination: &'a FsTarget,
        options: &'a FsMoveOptions,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsMoveOutcome> {
        self.mutate("move_file", source, Some(destination), signal, move || {
            if source.key() == destination.key() {
                return Err(FsError::new(
                    FsErrorCode::SameTarget,
                    "source and destination refer to the same target",
                ));
            }
            let limit = self.config.max_text_bytes;
            let src = source.clone();
            let dst = destination.clone();
            let options = file_system::MoveRequest {
                source_guard: options.source_guard.clone(),
                destination_intent: options.destination_intent.clone(),
                hunks: options
                    .hunks
                    .as_deref()
                    .map(|hunks| copy_hunks(hunks, limit))
                    .transpose(),
            };
            let diff_limit = self.config.diff_basis_max_bytes;
            Ok(move |signal| {
                file_system::move_file(&src, &dst, options, limit, diff_limit, &signal)
            })
        })
    }
}

impl ManagedFileSystem {
    /// Keep the locks inside the blocking task even when its caller stops awaiting it.
    fn mutate<'a, T: Send + 'static, F>(
        &'a self,
        op: &'static str,
        target: &'a FsTarget,
        other: Option<&'a FsTarget>,
        signal: &'a CancellationToken,
        prepare: impl FnOnce() -> Result<F, FsError> + Send + 'a,
    ) -> FsFuture<'a, T>
    where
        F: FnOnce(CancellationToken) -> Result<T, FsError> + Send + 'static,
    {
        Box::pin(async move {
            file_system::check_cancelled(signal)?;
            let waiting = Instant::now();
            let key = target.key();
            let (first, second) = match other.map(FsTarget::key) {
                Some(other) if other.as_path() < key.as_path() => (other, Some(key)),
                Some(other) if other != key => (key, Some(other)),
                _ => (key, None),
            };
            let first = self.locks.acquire(first, signal).await?;
            let second = match second {
                Some(key) => Some(self.locks.acquire(key, signal).await?),
                None => None,
            };
            self.io.metrics.lock_wait(op, waiting.elapsed());
            file_system::check_cancelled(signal)?;
            if self.io.shutdown.is_cancelled() || self.io.generation.is_cancelled() {
                return Err(FsError::new(
                    FsErrorCode::Unavailable,
                    "filesystem provider is retired",
                ));
            }
            let operation = prepare()?;
            self.io
                .run(op, signal, move |signal| {
                    let _locks = (first, second);
                    operation(signal)
                })
                .await
        })
    }
}

/// Bound both sides of the parsed patch before copying it into the blocking task.
fn copy_hunks(hunks: &[FsPatchHunk], limit: usize) -> Result<Vec<FsPatchHunk>, FsError> {
    let too_large = || {
        FsError::new(
            FsErrorCode::TooLarge,
            "patch text exceeds the configured limit",
        )
    };
    if hunks.len() > limit.saturating_add(1) {
        return Err(too_large());
    }
    let (mut old_bytes, mut new_bytes, mut context_bytes) = (0usize, 0usize, 0usize);
    for hunk in hunks {
        if let Some(context) = &hunk.context {
            context_bytes = context_bytes
                .saturating_add(context.len())
                .saturating_add(1);
            if context_bytes > limit.saturating_add(1) {
                return Err(too_large());
            }
        }
        for (lines, total) in [
            (&hunk.old_lines, &mut old_bytes),
            (&hunk.new_lines, &mut new_bytes),
        ] {
            for line in lines {
                // Count separators between lines. A last line can be unterminated.
                *total = total.saturating_add(line.len()).saturating_add(1);
                if *total > limit.saturating_add(1) {
                    return Err(too_large());
                }
            }
        }
    }
    Ok(hunks.to_vec())
}
