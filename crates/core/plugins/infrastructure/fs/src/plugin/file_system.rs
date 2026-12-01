use crate::file_system;
use agent_runtime_activity::DetachedWrites;
use cordis_plugin_sdk::{GenerationCancellation, InjectSpec, Plugin, PluginRunContext, Service};
use core_contracts::{
    CallContext, CancellationToken, SessionId,
    config::FileSystemProfile,
    fs::{
        FsAccessMode, FsByteRange, FsDirEntry, FsEditIntent, FsEditOutcome, FsError, FsErrorCode,
        FsLineRange, FsLiteralEdit, FsMutationOwner, FsReadState, FsStat, FsTarget, FsTextRead,
        FsTextSlice, FsVersion, FsWriteIntent, FsWriteOutcome,
    },
};
use core_services::base::{
    FileAccessPolicyService, FileStore, FileSystemService, FsFuture, FsTextStream,
};
use sha2::{Digest, Sha256};
use std::{
    convert::Infallible,
    io,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Instant, SystemTime},
};
use tracing::Instrument;

pub struct FileSystemPlugin;

/// Capacity of the per-session read-before-write store.
#[derive(Clone, Debug)]
pub struct ReadStateConfig {
    pub max_entries: usize,
    pub max_bytes: usize,
}

impl Default for ReadStateConfig {
    fn default() -> Self {
        Self {
            max_entries: 100,
            max_bytes: 25 * 1024 * 1024,
        }
    }
}

#[derive(Clone, Debug)]
pub struct FileSystemConfig {
    pub cwd: PathBuf,
    pub max_text_bytes: usize,
    pub diff_basis_max_bytes: usize,
    pub max_dir_entries: usize,
    pub sandboxed: bool,
    pub read_state: ReadStateConfig,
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
            read_state: ReadStateConfig::default(),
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
        if !(16..=65_536).contains(&config.read_state.max_entries)
            || !(1024 * 1024..=1024 * 1024 * 1024).contains(&config.read_state.max_bytes)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid fs read state capacity",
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
            read_state: Arc::new(file_system::ReadStateStore::new(
                file_system::ReadStateLimits {
                    max_entries: config.read_state.max_entries,
                    max_bytes: config.read_state.max_bytes,
                },
            )),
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
    read_state: Arc<file_system::ReadStateStore>,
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

impl ManagedFileSystem {
    /// Records a baseline under the target lock after verifying that the path
    /// still names the version that was read.
    async fn record_read(
        &self,
        ticket: Option<file_system::ReadTicket>,
        target: &FsTarget,
        content: &str,
        range: Option<FsLineRange>,
        version: &FsVersion,
        signal: &CancellationToken,
    ) -> Result<(), FsError> {
        let Some(ticket) = ticket else {
            return Ok(());
        };
        let lock = self.locks.acquire(target.key(), signal).await?;
        let read_state = Arc::clone(&self.read_state);
        let metrics = Arc::clone(&self.io.metrics);
        let target = target.clone();
        let content = content.to_owned();
        let version = version.clone();
        self.io
            .run("record_read_state", signal, move |signal| {
                let _lock = lock;
                file_system::check_cancelled(&signal)?;
                let current = file_system::stat(&target)?;
                if current.as_ref().map(|info| &info.version) != Some(&version) {
                    return Err(FsError::new(
                        FsErrorCode::StaleVersion,
                        "file changed while it was being read",
                    ));
                }
                let now = SystemTime::now();
                let before = read_state_counts(&read_state);
                read_state.record(
                    &ticket,
                    &target,
                    FsReadState {
                        version,
                        content_hash: content_hash(content.as_bytes()),
                        mtime: now,
                        range,
                        read_at: now,
                    },
                    content.len(),
                );
                observe_read_state(&metrics, &read_state, before);
                Ok(())
            })
            .await
    }
}

fn content_hash(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

type ReadStateCounts = (usize, u64);

fn read_state_counts(store: &file_system::ReadStateStore) -> ReadStateCounts {
    (store.entries(), store.evicted())
}

fn observe_read_state(
    metrics: &file_system::FsMetrics,
    store: &file_system::ReadStateStore,
    before: ReadStateCounts,
) {
    let after = read_state_counts(store);
    metrics.read_state_entries(after.0 as i64 - before.0 as i64);
    metrics.read_state_evicted(after.1.saturating_sub(before.1));
}

impl FileStore for ManagedFileSystem {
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

    fn read_text_range<'a>(
        &'a self,
        target: &'a FsTarget,
        range: FsLineRange,
        byte_limit: usize,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsTextSlice> {
        let target = target.clone();
        let limit = self.config.max_text_bytes;
        Box::pin(self.io.run("read_text_range", signal, move |signal| {
            file_system::read_text_range(&target, range, byte_limit, limit, &signal)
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
            let lock = self.acquire(target.key(), "write_text", signal).await?;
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
            let lock = self.acquire(target.key(), "edit_text", signal).await?;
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

    fn direct_edit<'a>(
        &'a self,
        target: &'a FsTarget,
        edit: &'a FsLiteralEdit,
        context: Option<&'a CallContext>,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsEditOutcome> {
        Box::pin(async move {
            file_system::check_cancelled(signal)?;
            let limit = self.config.max_text_bytes;
            if edit.old_string.len() > limit || edit.new_string.len() > limit {
                return Err(file_system::too_large(limit));
            }
            let read_state = Arc::clone(&self.read_state);
            let metrics = Arc::clone(&self.io.metrics);
            let lock = self.acquire(target.key(), "direct_edit", signal).await?;
            let target = target.clone();
            let edit = edit.clone();
            let sandbox = self.sandbox.clone();
            let context = context.cloned();
            self.io
                .run("direct_edit", signal, move |signal| {
                    let _lock = lock;
                    if let Some(sandbox) = sandbox {
                        sandbox.check(&target, context.as_ref())?;
                    }
                    let outcome = file_system::edit_text(
                        &target,
                        &edit,
                        &FsEditIntent::Unconditional,
                        limit,
                        &signal,
                    );
                    if outcome.is_ok() {
                        // The edit changed the file behind every session's back.
                        let before = read_state_counts(&read_state);
                        read_state.invalidate_target(&target);
                        observe_read_state(&metrics, &read_state, before);
                    }
                    outcome
                })
                .await
        })
    }

    fn read_text_for<'a>(
        &'a self,
        owner: &'a FsMutationOwner,
        target: &'a FsTarget,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsTextRead> {
        Box::pin(async move {
            let ticket = self.read_state.begin(owner);
            let read = self.read_text(target, signal).await?;
            self.record_read(ticket, target, &read.text, None, &read.version, signal)
                .await?;
            Ok(read)
        })
    }

    fn read_text_range_for<'a>(
        &'a self,
        owner: &'a FsMutationOwner,
        target: &'a FsTarget,
        range: FsLineRange,
        byte_limit: usize,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsTextSlice> {
        Box::pin(async move {
            let ticket = self.read_state.begin(owner);
            let slice = self
                .read_text_range(target, range, byte_limit, signal)
                .await?;
            self.record_read(
                ticket,
                target,
                &slice.text,
                Some(slice.range),
                &slice.version,
                signal,
            )
            .await?;
            Ok(slice)
        })
    }

    fn probe_read_state(&self, owner: &FsMutationOwner, target: &FsTarget) -> Option<FsReadState> {
        self.read_state.probe(owner, target)
    }

    fn record_read_state(
        &self,
        owner: &FsMutationOwner,
        target: &FsTarget,
        state: FsReadState,
    ) -> Result<(), FsError> {
        let Some(ticket) = self.read_state.begin(owner) else {
            return Err(FsError::new(
                FsErrorCode::NotObserved,
                "a read record needs a session",
            ));
        };
        if self.read_state.record(&ticket, target, state, 0) {
            Ok(())
        } else {
            Err(FsError::new(
                FsErrorCode::NotObserved,
                "the read record was not accepted",
            ))
        }
    }

    fn end_session(&self, session: SessionId) {
        self.read_state.end_session(session);
    }

    fn write_text_for<'a>(
        &'a self,
        owner: &'a FsMutationOwner,
        target: &'a FsTarget,
        content: &'a str,
        touched: Option<FsLineRange>,
        context: Option<&'a CallContext>,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsWriteOutcome> {
        Box::pin(async move {
            file_system::check_cancelled(signal)?;
            if content.len() > self.config.max_text_bytes {
                return Err(file_system::too_large(self.config.max_text_bytes));
            }
            let lock = self.acquire(target.key(), "write_text_for", signal).await?;
            let read_state = Arc::clone(&self.read_state);
            let metrics = Arc::clone(&self.io.metrics);
            let target = target.clone();
            let owner = owner.clone();
            let content = content.to_owned();
            let diff_limit = self.config.diff_basis_max_bytes;
            let sandbox = self.sandbox.clone();
            let context = context.cloned();
            self.io
                .run("write_text_for", signal, move |signal| {
                    let _lock = lock;
                    if let Some(sandbox) = sandbox {
                        sandbox.check(&target, context.as_ref())?;
                    }
                    let state = read_state.probe(&owner, &target);
                    let existing = file_system::stat(&target)?;
                    let intent = file_system::derive_intent(
                        &target,
                        existing.as_ref(),
                        state.as_ref(),
                        touched,
                    )?;
                    let outcome =
                        file_system::write_text(&target, &content, &intent, diff_limit, &signal)?;
                    if let Some(version) = &outcome.version {
                        let ticket = read_state.begin(&owner);
                        if let Some(ticket) = ticket {
                            let now = SystemTime::now();
                            let before = read_state_counts(&read_state);
                            read_state.record(
                                &ticket,
                                &target,
                                FsReadState {
                                    version: version.clone(),
                                    content_hash: content_hash(content.as_bytes()),
                                    mtime: now,
                                    range: None,
                                    read_at: now,
                                },
                                content.len(),
                            );
                            observe_read_state(&metrics, &read_state, before);
                        }
                    }
                    Ok(outcome)
                })
                .await
        })
    }
}

impl ManagedFileSystem {
    async fn acquire(
        &self,
        key: &core_contracts::fs::FsTargetKey,
        op: &'static str,
        signal: &CancellationToken,
    ) -> Result<file_system::TargetGuard, FsError> {
        let waiting = Instant::now();
        let guard = self.locks.acquire(key, signal).await?;
        self.io.metrics.lock_wait(op, waiting.elapsed());
        Ok(guard)
    }
}
