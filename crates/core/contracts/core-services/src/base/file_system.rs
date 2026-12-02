//! The Cordis service contract for trusted local filesystem operations.

use cordis_rs::Service;
use core_contracts::{
    CancellationToken,
    fs::{FsError, FsStat, FsTarget, FsTextRead, FsWriteIntent, FsWriteOutcome},
};
use std::{future::Future, path::Path, pin::Pin, sync::Arc};

/// A cancellable local filesystem operation.
pub type FsFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, FsError>> + Send + 'a>>;

/// Local filesystem capabilities consumed by trusted Core callers.
pub trait FileStore: Send + Sync + 'static {
    /// Resolves a local path, including one whose final entry does not yet exist.
    fn resolve<'a>(
        &'a self,
        path: &'a Path,
        cwd: Option<&'a Path>,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsTarget>;

    /// Inspects a target, returning no metadata for a missing entry.
    fn stat<'a>(
        &'a self,
        target: &'a FsTarget,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, Option<FsStat>>;

    /// Reads complete UTF-8 text up to the provider's configured limit.
    fn read_text<'a>(
        &'a self,
        target: &'a FsTarget,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsTextRead>;

    /// Reads the complete regular file if it fits the caller's byte limit.
    fn read_bytes<'a>(
        &'a self,
        target: &'a FsTarget,
        max_bytes: u64,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, Vec<u8>>;

    /// Publishes text atomically if the caller's explicit condition holds.
    fn write_text<'a>(
        &'a self,
        target: &'a FsTarget,
        content: &'a str,
        intent: FsWriteIntent,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsWriteOutcome>;
}

/// The in-process Cordis handle for a local file provider.
#[derive(Clone)]
pub struct FileSystemService(Arc<dyn FileStore>);

impl Service for FileSystemService {
    const NAME: &'static str = "codeagent.fs";
}

impl FileSystemService {
    /// Wraps a provider in the typed service published by Cordis.
    pub fn new(store: impl FileStore) -> Self {
        Self(Arc::new(store))
    }

    /// Resolves a local path.
    pub async fn resolve(
        &self,
        path: &Path,
        cwd: Option<&Path>,
        signal: &CancellationToken,
    ) -> Result<FsTarget, FsError> {
        self.0.resolve(path, cwd, signal).await
    }

    /// Looks up target metadata.
    pub async fn stat(
        &self,
        target: &FsTarget,
        signal: &CancellationToken,
    ) -> Result<Option<FsStat>, FsError> {
        self.0.stat(target, signal).await
    }

    /// Reads bounded UTF-8 text and its version.
    pub async fn read_text(
        &self,
        target: &FsTarget,
        signal: &CancellationToken,
    ) -> Result<FsTextRead, FsError> {
        self.0.read_text(target, signal).await
    }

    /// Reads the file within the given byte limit.
    pub async fn read_bytes(
        &self,
        target: &FsTarget,
        max_bytes: u64,
        signal: &CancellationToken,
    ) -> Result<Vec<u8>, FsError> {
        self.0.read_bytes(target, max_bytes, signal).await
    }

    /// Attempts an atomic create or version-guarded replacement.
    pub async fn write_text(
        &self,
        target: &FsTarget,
        content: &str,
        intent: FsWriteIntent,
        signal: &CancellationToken,
    ) -> Result<FsWriteOutcome, FsError> {
        self.0.write_text(target, content, intent, signal).await
    }
}
