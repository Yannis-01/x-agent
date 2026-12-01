//! Typed service slots for the filesystem provider and its access policy.

use cordis_rs::Service;
use core_contracts::{
    CallContext, CancellationToken, SessionId,
    fs::{
        FileAccessPolicy, FsAccessMode, FsByteRange, FsDirEntry, FsEditIntent, FsEditOutcome,
        FsError, FsLineRange, FsLiteralEdit, FsMutationOwner, FsReadState, FsStat, FsTarget,
        FsTextRead, FsTextSlice, FsWriteIntent, FsWriteOutcome,
    },
};
use futures_util::{Stream, stream};
use std::{
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    sync::Arc,
};

pub type FsFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, FsError>> + Send + 'a>>;
pub type FsTextStream = Pin<Box<dyn Stream<Item = Result<String, FsError>> + Send>>;

/// The capability surface of one execution world's filesystem.
///
/// Trusted entry points take an explicit intent. Model-driven entry points (`*_for`)
/// take the mutation owner and derive the intent from the owner's read records, so
/// read-before-write cannot be bypassed by omitting a flag.
pub trait FileStore: Send + Sync + 'static {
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

    /// Read a closed 1-based line window, truncating at a line boundary once the
    /// next whole line would exceed `byte_limit`.
    fn read_text_range<'a>(
        &'a self,
        target: &'a FsTarget,
        range: FsLineRange,
        byte_limit: usize,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsTextSlice>;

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

    /// Trusted write: the caller states the intent explicitly.
    fn write_text<'a>(
        &'a self,
        target: &'a FsTarget,
        content: &'a str,
        intent: FsWriteIntent,
        context: Option<&'a CallContext>,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsWriteOutcome>;

    /// Trusted literal edit: the caller states the intent explicitly.
    fn edit_text<'a>(
        &'a self,
        target: &'a FsTarget,
        edit: &'a FsLiteralEdit,
        intent: FsEditIntent,
        context: Option<&'a CallContext>,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsEditOutcome>;

    /// Trusted literal edit without a read record (the `sed -i` short path).
    /// Invalidates every session's read record of the target after it commits.
    fn direct_edit<'a>(
        &'a self,
        target: &'a FsTarget,
        edit: &'a FsLiteralEdit,
        context: Option<&'a CallContext>,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsEditOutcome>;

    /// Model-driven read that records a complete-view baseline for the owner.
    fn read_text_for<'a>(
        &'a self,
        owner: &'a FsMutationOwner,
        target: &'a FsTarget,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsTextRead>;

    /// Model-driven window read that records the effective range as the baseline.
    fn read_text_range_for<'a>(
        &'a self,
        owner: &'a FsMutationOwner,
        target: &'a FsTarget,
        range: FsLineRange,
        byte_limit: usize,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsTextSlice>;

    /// The owner's current read record, if any.
    fn probe_read_state(&self, owner: &FsMutationOwner, target: &FsTarget) -> Option<FsReadState>;

    /// Records a baseline computed by a trusted reader (for example a notebook
    /// parser) so that model-driven writes can build on it.
    fn record_read_state(
        &self,
        owner: &FsMutationOwner,
        target: &FsTarget,
        state: FsReadState,
    ) -> Result<(), FsError>;

    /// Forgets every read record of the session; in-flight reads of that session
    /// can no longer record a baseline.
    fn end_session(&self, session: SessionId);

    /// Model-driven write: the intent is derived from the owner's read record.
    /// `touched` declares the edited line range and is required for partial views.
    fn write_text_for<'a>(
        &'a self,
        owner: &'a FsMutationOwner,
        target: &'a FsTarget,
        content: &'a str,
        touched: Option<FsLineRange>,
        context: Option<&'a CallContext>,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsWriteOutcome>;
}

#[derive(Clone)]
pub struct FileSystemService(Arc<dyn FileStore>);

impl Service for FileSystemService {
    const NAME: &'static str = "codeagent.fs";
}

impl FileSystemService {
    pub fn new(store: impl FileStore) -> Self {
        Self(Arc::new(store))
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

    pub async fn read_text_range(
        &self,
        target: &FsTarget,
        range: FsLineRange,
        byte_limit: usize,
        signal: &CancellationToken,
    ) -> Result<FsTextSlice, FsError> {
        self.0
            .read_text_range(target, range, byte_limit, signal)
            .await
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

    pub async fn direct_edit(
        &self,
        target: &FsTarget,
        edit: &FsLiteralEdit,
        context: Option<&CallContext>,
        signal: &CancellationToken,
    ) -> Result<FsEditOutcome, FsError> {
        self.0.direct_edit(target, edit, context, signal).await
    }

    pub async fn read_text_for(
        &self,
        owner: &FsMutationOwner,
        target: &FsTarget,
        signal: &CancellationToken,
    ) -> Result<FsTextRead, FsError> {
        self.0.read_text_for(owner, target, signal).await
    }

    pub async fn read_text_range_for(
        &self,
        owner: &FsMutationOwner,
        target: &FsTarget,
        range: FsLineRange,
        byte_limit: usize,
        signal: &CancellationToken,
    ) -> Result<FsTextSlice, FsError> {
        self.0
            .read_text_range_for(owner, target, range, byte_limit, signal)
            .await
    }

    pub fn probe_read_state(
        &self,
        owner: &FsMutationOwner,
        target: &FsTarget,
    ) -> Option<FsReadState> {
        self.0.probe_read_state(owner, target)
    }

    pub fn record_read_state(
        &self,
        owner: &FsMutationOwner,
        target: &FsTarget,
        state: FsReadState,
    ) -> Result<(), FsError> {
        self.0.record_read_state(owner, target, state)
    }

    pub fn end_session(&self, session: SessionId) {
        self.0.end_session(session);
    }

    pub async fn write_text_for(
        &self,
        owner: &FsMutationOwner,
        target: &FsTarget,
        content: &str,
        touched: Option<FsLineRange>,
        context: Option<&CallContext>,
        signal: &CancellationToken,
    ) -> Result<FsWriteOutcome, FsError> {
        self.0
            .write_text_for(owner, target, content, touched, context, signal)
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
