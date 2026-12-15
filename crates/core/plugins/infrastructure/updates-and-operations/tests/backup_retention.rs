use codeagent_plugin_updates_and_operations::backup::{
    catalog::{DATABASE_FILE, MANIFEST_FILE, PREFIX},
    retention::{RetentionBackend, prune_daily},
};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy)]
struct Manifest {
    time: u64,
    sessions: &'static [&'static str],
}

struct Backend {
    verified: Manifest,
    permit: bool,
}

impl RetentionBackend for Backend {
    type Manifest = Manifest;

    fn guards_retention(&self) -> bool {
        true
    }
    fn eligible(&self, _: &Manifest) -> bool {
        true
    }
    fn session_ids(manifest: &Manifest) -> impl Iterator<Item = &str> {
        manifest.sessions.iter().copied()
    }
    fn completed_at(manifest: &Manifest) -> u64 {
        manifest.time
    }

    fn verify(
        &self,
        _: &Path,
        cancelled: impl Fn() -> bool + Send + Sync + Clone + 'static,
    ) -> io::Result<Manifest> {
        if cancelled() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        Ok(self.verified)
    }

    fn with_removal_permit(
        &self,
        _: &Manifest,
        retained: Option<&Manifest>,
        remove: impl FnOnce() -> io::Result<()>,
    ) -> Option<io::Result<()>> {
        assert_eq!(
            retained.map(|manifest| manifest.time),
            Some(self.verified.time)
        );
        self.permit.then(remove)
    }
}

fn bundle(root: &Path, date: &str, manifest: Manifest) -> (String, PathBuf, Manifest) {
    let name = format!("{PREFIX}{date}");
    let path = root.join(&name);
    fs::create_dir(&path).unwrap();
    fs::write(path.join(DATABASE_FILE), b"image").unwrap();
    fs::write(path.join(MANIFEST_FILE), b"manifest").unwrap();
    (name, path, manifest)
}

#[test]
fn prunes_only_after_verification_and_with_a_removal_permit() {
    for (cancelled, permit) in [(false, true), (false, false), (true, true)] {
        let root = tempfile::tempdir().unwrap();
        let active = bundle(
            root.path(),
            "2026-12-15",
            Manifest {
                time: 3,
                sessions: &["new", "old"],
            },
        );
        let shared = bundle(
            root.path(),
            "2026-12-14",
            Manifest {
                time: 2,
                sessions: &["new", "old"],
            },
        );
        let independent = bundle(
            root.path(),
            "2026-12-13",
            Manifest {
                time: 1,
                sessions: &["old"],
            },
        );
        let active_path = active.1.clone();
        let shared_path = shared.1.clone();
        let retained_path = independent.1.clone();
        let active_manifest = active.2;
        let backend = Backend {
            verified: independent.2,
            permit,
        };
        let result = prune_daily(
            &backend,
            "2026-12-15",
            &active_path,
            &active_manifest,
            vec![active, shared, independent],
            move || cancelled,
        );
        if cancelled {
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
        } else {
            result.unwrap();
        }
        assert!(active_path.is_dir());
        assert!(retained_path.is_dir());
        assert_eq!(shared_path.is_dir(), cancelled || !permit);
    }
}
