use crate::{
    exec::GitExec,
    repo::{RepoResolver, read_current_branch, read_head_commit},
};
use git_contracts::{GitError, GitHeadChanged, GitWatchGuard};
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::sync::{mpsc, oneshot};

pub async fn watch_git_head(
    exec: Arc<GitExec>,
    resolver: Arc<RepoResolver>,
    dir: PathBuf,
    tx: mpsc::UnboundedSender<GitHeadChanged>,
    retired: Arc<AtomicBool>,
) -> Result<GitWatchGuard, GitError> {
    let Some(info) = resolver.resolve_repo(&dir).await? else {
        return Err(GitError::NotARepository);
    };
    let watch_target = info.git_dir.clone();
    let (fs_tx, mut fs_rx) = mpsc::unbounded_channel::<()>();
    let mut watcher = RecommendedWatcher::new(
        move |res: notify::Result<notify::Event>| {
            if let Ok(event) = res
                && matches!(
                    event.kind,
                    EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)
                )
            {
                let touches_head = event
                    .paths
                    .iter()
                    .any(|p| p.file_name().and_then(|n| n.to_str()) == Some("HEAD"));
                if touches_head {
                    let _ = fs_tx.send(());
                }
            }
        },
        notify::Config::default(),
    )
    .map_err(|err| GitError::Io(err.to_string()))?;

    watcher
        .watch(&watch_target, RecursiveMode::NonRecursive)
        .map_err(|err| GitError::Io(err.to_string()))?;

    let (stop_tx, mut stop_rx) = oneshot::channel::<()>();
    tokio::spawn(async move {
        let _watcher = watcher;
        let mut last_state = (info.current_branch, info.head_commit);
        loop {
            tokio::select! {
                _ = &mut stop_rx => break,
                maybe = fs_rx.recv() => {
                    if maybe.is_none() || retired.load(Ordering::Acquire) {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(80)).await;
                    while fs_rx.try_recv().is_ok() {}
                    if retired.load(Ordering::Acquire) {
                        break;
                    }
                    resolver.invalidate_all();
                    let branch = read_current_branch(&exec, &dir).await.unwrap_or(None);
                    let commit = read_head_commit(&exec, &dir).await.unwrap_or(None);
                    let state = (branch.clone(), commit.clone());
                    if state != last_state {
                        last_state = state;
                        let _ = tx.send(GitHeadChanged {
                            watched_dir: dir.clone(),
                            branch,
                            head_commit: commit,
                        });
                    }
                }
            }
        }
    });

    Ok(GitWatchGuard::new(stop_tx))
}
