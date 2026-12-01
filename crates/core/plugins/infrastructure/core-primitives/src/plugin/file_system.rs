use crate::file_system;
use agent_runtime_activity::DetachedWrites;
use cordis_plugin_sdk::{GenerationCancellation, InjectSpec, Plugin, PluginRunContext, Service};
use core_contracts::{
    CallContext, CancellationToken,
    config::FileSystemProfile,
    fs::{
        FsAccessMode, FsByteRange, FsDirEntry, FsEditIntent, FsEditOutcome, FsError, FsErrorCode,
        FsLiteralEdit, FsStat, FsTarget, FsTextRead, FsWriteIntent, FsWriteOutcome,
    },
};
use core_services::base::{
    FileAccessPolicyService, FileSystemService, FsBackend, FsFuture, FsTextStream,
};
use std::{
    convert::Infallible,
    io,
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};
use tracing::Instrument;

pub struct FileSystemPlugin;

#[derive(Clone, Debug)]
pub struct FileSystemConfig {
    pub cwd: PathBuf,
    pub max_text_bytes: usize,
    pub diff_basis_max_bytes: usize,
    pub max_dir_entries: usize,
    pub sandboxed: bool,
}

impl FileSystemConfig {
    pub fn local(cwd: impl Into<PathBuf>) -> Self {
        let defaults = FileSystemProfile::default();
        Self {
            cwd: cwd.into(),
            max_text_bytes: defaults.max_text_bytes,
            diff_basis_max_bytes: defaults.diff_basis_max_bytes,
            max_dir_entries: defaults.max_dir_entries,
            sandboxed: false,
        }
    }

    pub fn sandboxed(cwd: impl Into<PathBuf>) -> Self {
        Self {
            sandboxed: true,
            ..Self::local(cwd)
        }
    }
}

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
                "invalid fs diff byte limit",
            ));
        }
        if !(1..=65536).contains(&config.max_dir_entries) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid fs directory entry limit",
            ));
        }
        Ok(config)
    }

    fn inject(&self, config: &Self::Input) -> InjectSpec {
        if config.sandboxed {
            InjectSpec::none().require::<FileAccessPolicyService>()
        } else {
            InjectSpec::none()
        }
    }

    async fn apply(&self, ctx: PluginRunContext, config: &Self::Input) -> Result<(), io::Error> {
        let sandbox = config
            .sandboxed
            .then(|| {
                ctx.service_snapshot::<FileAccessPolicyService>()
                    .map(file_system::SandboxedBackend)
            })
            .transpose()
            .map_err(io::Error::other)?;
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
                metrics: Arc::new(file_system::FsMetrics::new()),
                backend: if config.sandboxed {
                    "sandboxed"
                } else {
                    "local"
                },
            },
            locks: file_system::TargetLocks::default(),
            sandbox,
        })))
        .map_err(io::Error::other)?;
        Ok(())
    }
}

struct ManagedFileSystem {
    config: FileSystemConfig,
    io: OperationScope,
    locks: file_system::TargetLocks,
    sandbox: Option<file_system::SandboxedBackend>,
}

#[derive(Clone)]
struct OperationScope {
    activity: DetachedWrites,
    generation: GenerationCancellation,
    metrics: Arc<file_system::FsMetrics>,
    backend: &'static str,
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
            backend = self.backend,
            outcome = tracing::field::Empty,
            mode = tracing::field::Empty,
        );
        let result = self
            .dispatch(signal, operation)
            .instrument(span.clone())
            .await;
        let error = result.as_ref().err();
        span.record("outcome", error.map_or("ok", |error| error.code.as_str()));
        if let Some(mode) = error.and_then(|error| error.access_mode) {
            span.record("mode", mode.as_str());
        }
        self.metrics
            .operation(op, self.backend, start.elapsed(), error);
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

impl FsBackend for ManagedFileSystem {
    fn access_mode(&self) -> Option<FsAccessMode> {
        self.sandbox
            .as_ref()
            .map(|sandbox| sandbox.0.default_mode())
    }

    fn process_path_from_host_path(&self, path: &Path) -> Option<PathBuf> {
        path.is_absolute().then(|| path.to_owned())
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

    fn stream_text<'a>(
        &'a self,
        target: &'a FsTarget,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsTextStream> {
        Box::pin(async move {
            let target = target.clone();
            let io = self.io.clone();
            let reader = io
                .run("stream_text", signal, move |_| {
                    file_system::TextReader::open(target)
                })
                .await?;
            let signal = signal.clone();
            let stream = futures_util::stream::try_unfold(reader, move |mut reader| {
                let signal = signal.clone();
                let io = io.clone();
                async move {
                    io.run("stream_text_chunk", &signal, move |signal| {
                        let chunk = reader.next_chunk(&signal)?;
                        Ok(chunk.map(|chunk| (chunk, reader)))
                    })
                    .await
                }
            });
            let chunks: FsTextStream = Box::pin(stream);
            Ok(chunks)
        })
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

    fn read_byte_range<'a>(
        &'a self,
        target: &'a FsTarget,
        range: FsByteRange,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, Vec<u8>> {
        let target = target.clone();
        Box::pin(self.io.run("read_byte_range", signal, move |signal| {
            file_system::read_byte_range(&target, range, &signal)
        }))
    }

    fn list_dir<'a>(
        &'a self,
        target: &'a FsTarget,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, Vec<FsDirEntry>> {
        let target = target.clone();
        let limit = self.config.max_dir_entries;
        Box::pin(self.io.run("list_dir", signal, move |signal| {
            file_system::list_dir(&target, limit, &signal)
        }))
    }

    fn write_text<'a>(
        &'a self,
        target: &'a FsTarget,
        content: &'a str,
        intent: FsWriteIntent,
        context: Option<&'a CallContext>,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsWriteOutcome> {
        Box::pin(async move {
            file_system::check_cancelled(signal)?;
            if content.len() > self.config.max_text_bytes {
                return Err(file_system::too_large(self.config.max_text_bytes));
            }
            let waiting = Instant::now();
            let lock = self.locks.acquire(target.key(), signal).await?;
            self.io.metrics.lock_wait("write_text", waiting.elapsed());
            let target = target.clone();
            let content = content.to_owned();
            let diff_limit = self.config.diff_basis_max_bytes;
            let sandbox = self.sandbox.clone();
            let context = context.cloned();
            self.io
                .run("write_text", signal, move |signal| {
                    let _lock = lock;
                    if let Some(sandbox) = sandbox {
                        sandbox.check(&target, context.as_ref())?;
                    }
                    file_system::write_text(&target, &content, &intent, diff_limit, &signal)
                })
                .await
        })
    }

    fn edit_text<'a>(
        &'a self,
        target: &'a FsTarget,
        edit: &'a FsLiteralEdit,
        intent: FsEditIntent,
        context: Option<&'a CallContext>,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsEditOutcome> {
        Box::pin(async move {
            file_system::check_cancelled(signal)?;
            let limit = self.config.max_text_bytes;
            if edit.old_string.len() > limit || edit.new_string.len() > limit {
                return Err(file_system::too_large(limit));
            }
            let waiting = Instant::now();
            let lock = self.locks.acquire(target.key(), signal).await?;
            self.io.metrics.lock_wait("edit_text", waiting.elapsed());
            let target = target.clone();
            let edit = edit.clone();
            let sandbox = self.sandbox.clone();
            let context = context.cloned();
            self.io
                .run("edit_text", signal, move |signal| {
                    let _lock = lock;
                    if let Some(sandbox) = sandbox {
                        sandbox.check(&target, context.as_ref())?;
                    }
                    file_system::edit_text(&target, &edit, &intent, limit, &signal)
                })
                .await
        })
    }
}
