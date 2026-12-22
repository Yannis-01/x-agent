//! Daily backup pruning and selection of a verified historical recovery point.

use super::catalog::{date_suffix, remove_daily_backup};
use std::{
    cmp::Reverse,
    collections::HashSet,
    io,
    path::{Path, PathBuf},
};

/// Storage-specific verification and the deletion fence used during retention.
pub trait RetentionBackend {
    type Manifest;

    fn guards_retention(&self) -> bool;
    fn eligible(&self, manifest: &Self::Manifest) -> bool;
    fn session_ids(manifest: &Self::Manifest) -> impl Iterator<Item = &str>;
    fn completed_at(manifest: &Self::Manifest) -> u64;
    fn verify(
        &self,
        path: &Path,
        cancelled: impl Fn() -> bool + Send + Sync + Clone + 'static,
    ) -> io::Result<Self::Manifest>;
    fn with_removal_permit(
        &self,
        active: &Self::Manifest,
        retained: Option<&Self::Manifest>,
        remove: impl FnOnce() -> io::Result<()>,
    ) -> Option<io::Result<()>>;
}

pub fn select_verified_history<'a, B: RetentionBackend>(
    backend: &B,
    active: &B::Manifest,
    candidates: impl Iterator<Item = (&'a Path, &'a B::Manifest)>,
    cancelled: impl Fn() -> bool + Send + Sync + Clone + 'static,
) -> io::Result<Option<(PathBuf, B::Manifest)>>
where
    B::Manifest: 'a,
{
    if !backend.guards_retention() {
        return Ok(None);
    }
    let active_sessions: HashSet<_> = B::session_ids(active).collect();
    let mut candidates = candidates
        .filter(|(_, manifest)| backend.eligible(manifest))
        .map(|(path, manifest)| {
            let shared = B::session_ids(manifest)
                .filter(|session| active_sessions.contains(session))
                .count();
            (path, manifest, shared < active_sessions.len())
        })
        .collect::<Vec<_>>();
    // Prefer an independent backup, then the most recent backup in each group.
    candidates.sort_by_key(|(_, manifest, independent)| {
        Reverse((*independent, B::completed_at(manifest)))
    });
    for (path, _, _) in candidates {
        match backend.verify(path, cancelled.clone()) {
            Ok(manifest) if backend.eligible(&manifest) => {
                return Ok(Some((path.to_path_buf(), manifest)));
            }
            Ok(_) => (),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => return Err(error),
            Err(error) => {
                agent_telemetry::event!(Warn, "historical retention candidate was rejected");
                tracing::warn!(kind = ?error.kind(), "historical retention candidate was rejected")
            }
        }
    }
    Ok(None)
}

pub fn prune_daily<B: RetentionBackend>(
    backend: &B,
    oldest_retained_date: &str,
    active_path: &Path,
    active: &B::Manifest,
    candidates: Vec<(String, PathBuf, B::Manifest)>,
    cancelled: impl Fn() -> bool + Send + Sync + Clone + 'static,
) -> io::Result<()> {
    let expired = |name: &str| date_suffix(name).is_some_and(|date| date < oldest_retained_date);
    if !candidates.iter().any(|(name, _, _)| expired(name)) {
        return Ok(());
    }
    let retained = select_verified_history(
        backend,
        active,
        candidates
            .iter()
            .filter(|(_, path, _)| path != active_path)
            .map(|(_, path, manifest)| (path.as_path(), manifest)),
        cancelled.clone(),
    )?;
    for (name, directory, _) in candidates {
        if cancelled() {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "backup operation was cancelled",
            ));
        }
        if expired(&name) && retained.as_ref().is_none_or(|(path, _)| *path != directory) {
            let Some(result) = backend.with_removal_permit(
                active,
                retained.as_ref().map(|(_, manifest)| manifest),
                || remove_daily_backup(&directory),
            ) else {
                break;
            };
            result?;
        }
    }
    Ok(())
}
