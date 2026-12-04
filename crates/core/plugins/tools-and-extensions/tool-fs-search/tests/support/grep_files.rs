//! Narrow fault seams delegate every unaffected call to the real mounted FS.
use core_contracts::CancellationToken;
use fs_contracts::*;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

#[derive(Clone, Copy)]
pub enum Fault {
    Delete,
    Error(FsErrorCode),
    NoTime,
}

type Observations = Arc<Mutex<Vec<PathBuf>>>;
pub struct MetadataSeam {
    real: Arc<FileSystemService>,
    faults: HashMap<PathBuf, Fault>,
    observed: Observations,
}

impl MetadataSeam {
    pub fn new(
        real: Arc<FileSystemService>,
        faults: impl IntoIterator<Item = (PathBuf, Fault)>,
    ) -> (Self, Observations) {
        let observed = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                real,
                faults: faults.into_iter().collect(),
                observed: observed.clone(),
            },
            observed,
        )
    }
}

impl FileStore for MetadataSeam {
    fn resolve<'a>(
        &'a self,
        path: &'a Path,
        cwd: Option<&'a Path>,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsTarget> {
        Box::pin(self.real.resolve(path, cwd, signal))
    }
    fn stat<'a>(
        &'a self,
        target: &'a FsTarget,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, Option<FsStat>> {
        Box::pin(async move {
            self.observed
                .lock()
                .unwrap()
                .push(target.display_path().to_owned());
            let fault = self.faults.get(target.display_path());
            match fault {
                Some(Fault::Delete) => std::fs::remove_file(target.display_path()).unwrap(),
                Some(Fault::Error(code)) => {
                    return Err(FsError::new(*code, "explicit metadata fault seam"));
                }
                _ => {}
            }
            let mut result = self.real.stat(target, signal).await?;
            if matches!(fault, Some(Fault::NoTime))
                && let Some(metadata) = &mut result
            {
                metadata.modified = None;
            }
            Ok(result)
        })
    }
    fn read_text<'a>(
        &'a self,
        target: &'a FsTarget,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsTextRead> {
        Box::pin(self.real.read_text(target, signal))
    }
    fn read_bytes<'a>(
        &'a self,
        target: &'a FsTarget,
        max_bytes: u64,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, Vec<u8>> {
        Box::pin(self.real.read_bytes(target, max_bytes, signal))
    }
    fn write_text<'a>(
        &'a self,
        target: &'a FsTarget,
        content: &'a str,
        intent: FsWriteIntent,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsWriteOutcome> {
        Box::pin(self.real.write_text(target, content, intent, signal))
    }
}
