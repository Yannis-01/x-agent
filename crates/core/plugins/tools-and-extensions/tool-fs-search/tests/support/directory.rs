//! Runtime-local fixture directory; never reused and never a pre-existing path.
use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

/// Owns only a freshly created directory on the platform running the test.
/// A cross-compilation manifest path may belong to a different OS entirely.
pub struct ShellTestDirectory {
    path: PathBuf,
    parent: PathBuf,
}

impl ShellTestDirectory {
    pub fn create() -> Self {
        // Cargo and the packaged test harness may execute from a read-only checkout.
        let parent = std::env::temp_dir();
        assert!(
            parent.is_absolute(),
            "runtime fixture parent must be absolute"
        );
        std::fs::create_dir_all(&parent).unwrap();
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = parent.join(format!(
            "search-{}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // Never reuse or delete a pre-existing fixture directory.
        std::fs::create_dir(&path).unwrap();
        Self { path, parent }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ShellTestDirectory {
    fn drop(&mut self) {
        assert!(self.path.is_absolute());
        assert_eq!(self.path.parent(), Some(self.parent.as_path()));
        if let Err(error) = std::fs::remove_dir_all(&self.path) {
            eprintln!("retained search fixture {}: {error}", self.path.display());
        }
    }
}
