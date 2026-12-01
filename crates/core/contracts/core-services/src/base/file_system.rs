//! Typed service slot for the filesystem provider selected by the composition root.

use cordis_rs::{Event, Service};
use core_contracts::{
    CallContext, CancellationToken, SessionId,
    fs::{
        FileAccessPolicy, FsAccessMode, FsByteRange, FsDirEntry, FsEditIntent, FsEditOutcome,
        FsError, FsLiteralEdit, FsMutationOwner, FsObservation, FsStat, FsTarget, FsTextRead,
        FsWriteIntent, FsWriteOutcome,
    },
};
use futures_util::{Stream, stream};
use std::{
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    sync::Arc,
    time::Instant,
};

pub type FsFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, FsError>> + Send + 'a>>;
pub type FsTextStream = Pin<Box<dyn Stream<Item = Result<String, FsError>> + Send>>;

pub trait FsBackend: Send + Sync + 'static {
    fn access_mode(&self) -> Option<FsAccessMode> {
        None
    }

    fn process_path_from_host_path(&self, _path: &Path) -> Option<PathBuf> {
        None
    }

    fn resolve<'a>(
        &'a self,
        path: &'a Path,
        cwd: Option<&'a Path>,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsTarget>;

    fn stat<'a>(
        &'a self,
        target: &'a FsTarget,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, Option<FsStat>>;

    fn read_text<'a>(
        &'a self,
        target: &'a FsTarget,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsTextRead>;

    fn stream_text<'a>(
        &'a self,
        target: &'a FsTarget,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsTextStream> {
        Box::pin(async move {
            let read = self.read_text(target, signal).await?;
            let chunks: FsTextStream = Box::pin(stream::iter([Ok(read.text)]));
            Ok(chunks)
        })
    }

    fn read_bytes<'a>(
        &'a self,
        target: &'a FsTarget,
        max_bytes: u64,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, Vec<u8>>;

    fn read_byte_range<'a>(
        &'a self,
        target: &'a FsTarget,
        range: FsByteRange,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, Vec<u8>>;

    fn list_dir<'a>(
        &'a self,
        target: &'a FsTarget,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, Vec<FsDirEntry>>;

    fn write_text<'a>(
        &'a self,
        target: &'a FsTarget,
        content: &'a str,
        intent: FsWriteIntent,
        context: Option<&'a CallContext>,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsWriteOutcome>;

    fn edit_text<'a>(
        &'a self,
        target: &'a FsTarget,
        edit: &'a FsLiteralEdit,
        intent: FsEditIntent,
        context: Option<&'a CallContext>,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsEditOutcome>;
}

#[derive(Clone)]
pub struct FileSystemService(Arc<dyn FsBackend>);

impl Service for FileSystemService {
    const NAME: &'static str = "codeagent.fs";
}

impl FileSystemService {
    pub fn new(backend: impl FsBackend) -> Self {
        Self(Arc::new(backend))
    }

    pub fn access_mode(&self) -> Option<FsAccessMode> {
        self.0.access_mode()
    }

    pub fn process_path_from_host_path(&self, path: &Path) -> Option<PathBuf> {
        self.0.process_path_from_host_path(path)
    }

    /// Resolve a path in the caller's execution world, including a missing final target.
    pub async fn resolve(
        &self,
        path: &Path,
        cwd: Option<&Path>,
        signal: &CancellationToken,
    ) -> Result<FsTarget, FsError> {
        self.0.resolve(path, cwd, signal).await
    }

    pub async fn stat(
        &self,
        target: &FsTarget,
        signal: &CancellationToken,
    ) -> Result<Option<FsStat>, FsError> {
        self.0.stat(target, signal).await
    }

    pub async fn read_text(
        &self,
        target: &FsTarget,
        signal: &CancellationToken,
    ) -> Result<FsTextRead, FsError> {
        self.0.read_text(target, signal).await
    }

    pub async fn stream_text(
        &self,
        target: &FsTarget,
        signal: &CancellationToken,
    ) -> Result<FsTextStream, FsError> {
        self.0.stream_text(target, signal).await
    }

    pub async fn read_bytes(
        &self,
        target: &FsTarget,
        max_bytes: u64,
        signal: &CancellationToken,
    ) -> Result<Vec<u8>, FsError> {
        self.0.read_bytes(target, max_bytes, signal).await
    }

    pub async fn read_byte_range(
        &self,
        target: &FsTarget,
        range: FsByteRange,
        signal: &CancellationToken,
    ) -> Result<Vec<u8>, FsError> {
        self.0.read_byte_range(target, range, signal).await
    }

    pub async fn list_dir(
        &self,
        target: &FsTarget,
        signal: &CancellationToken,
    ) -> Result<Vec<FsDirEntry>, FsError> {
        self.0.list_dir(target, signal).await
    }

    pub async fn write_text(
        &self,
        target: &FsTarget,
        content: &str,
        intent: FsWriteIntent,
        context: Option<&CallContext>,
        signal: &CancellationToken,
    ) -> Result<FsWriteOutcome, FsError> {
        self.0
            .write_text(target, content, intent, context, signal)
            .await
    }

    pub async fn edit_text(
        &self,
        target: &FsTarget,
        edit: &FsLiteralEdit,
        intent: FsEditIntent,
        context: Option<&CallContext>,
        signal: &CancellationToken,
    ) -> Result<FsEditOutcome, FsError> {
        self.0
            .edit_text(target, edit, intent, context, signal)
            .await
    }
}

/// Authoritative per-call file policy. A tool supplies its execution context; the
/// policy provider owns the resulting mode and roots.
pub trait FileAccessPolicyBackend: Send + Sync + 'static {
    fn resolve(&self, context: Option<&CallContext>) -> Result<FileAccessPolicy, FsError>;
    fn default_mode(&self) -> FsAccessMode;
}

pub struct FileAccessPolicyService(Arc<dyn FileAccessPolicyBackend>);

impl Service for FileAccessPolicyService {
    const NAME: &'static str = "codeagent.fs.access-policy";
}

impl FileAccessPolicyService {
    pub fn new(backend: impl FileAccessPolicyBackend) -> Self {
        Self(Arc::new(backend))
    }

    pub fn resolve(&self, context: Option<&CallContext>) -> Result<FileAccessPolicy, FsError> {
        self.0.resolve(context)
    }

    pub fn default_mode(&self) -> FsAccessMode {
        self.0.default_mode()
    }
}

#[derive(Clone, Debug)]
pub struct FsIntentArgs {
    pub target: FsTarget,
    pub owner: Option<FsMutationOwner>,
}

#[derive(Clone, Debug)]
pub struct FsObservedArgs {
    pub target: FsTarget,
    pub owner: Option<FsMutationOwner>,
    /// None invalidates an observation when a committed version cannot be attributed.
    pub observation: Option<FsObservation>,
    /// When the operation began. A result started before its session ended is dropped.
    pub started_at: Instant,
    /// When the operation produced this result. An older result never replaces a newer one.
    pub completed_at: Instant,
}

pub struct FsWriteIntentEvent;
impl Event for FsWriteIntentEvent {
    const NAME: &'static str = "fs/write-intent";
    type Args = FsIntentArgs;
    type Output = Result<FsWriteIntent, FsError>;
}

pub struct FsEditIntentEvent;
impl Event for FsEditIntentEvent {
    const NAME: &'static str = "fs/edit-intent";
    type Args = FsIntentArgs;
    type Output = Result<FsEditIntent, FsError>;
}

pub struct FsObservedEvent;
impl Event for FsObservedEvent {
    const NAME: &'static str = "fs/observed";
    type Args = FsObservedArgs;
    type Output = ();
}

pub struct FsSessionEndedEvent;
impl Event for FsSessionEndedEvent {
    const NAME: &'static str = "fs/session-ended";
    type Args = SessionId;
    type Output = ();
}
