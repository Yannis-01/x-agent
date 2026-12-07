//! Local, nonrecursive filesystem invalidations with acknowledged teardown.
use super::{check_cancelled, io_error, path};
use agent_runtime_activity::DetachedWritePermit;
use core_contracts::CancellationToken;
use fs_contracts::{
    FsEntryType, FsError, FsErrorCode, FsFuture, FsTarget, FsWatchCallback, FsWatchHandle,
    FsWatchSubscription,
};
use notify::{EventKind, RecursiveMode, Watcher};
use std::{
    path::Path,
    sync::{Arc, Mutex},
};
use tokio::sync::{Notify, watch};

tokio::task_local! {
    static ACTIVE_CALLBACK: watch::Receiver<bool>;
}

struct Subscription {
    closing: CancellationToken,
    done: watch::Receiver<bool>,
}

impl FsWatchSubscription for Subscription {
    fn request_close(&self) {
        self.closing.cancel();
    }

    fn close(&self) -> FsFuture<'_, ()> {
        self.request_close();
        let mut done = self.done.clone();
        Box::pin(async move {
            if ACTIVE_CALLBACK
                .try_with(|active| active.same_channel(&done))
                .unwrap_or(false)
            {
                return Err(FsError::new(
                    FsErrorCode::IoError,
                    "watch callback cannot wait for its own completion",
                ));
            }
            done.wait_for(|done| *done)
                .await
                .map_err(|_| FsError::new(FsErrorCode::IoError, "watch worker stopped"))?;
            Ok(())
        })
    }
}

struct Changes {
    ready: Notify,
    error: Mutex<Option<notify::Error>>,
}

fn affects(path: &Path, directory: bool, event: &notify::Event) -> bool {
    !matches!(event.kind, EventKind::Access(_))
        && (event.need_rescan()
            || event.paths.is_empty()
            || event
                .paths
                .iter()
                .any(|entry| entry == path || (directory && entry.parent() == Some(path))))
}

fn watch_error(error: notify::Error, path: &Path) -> FsError {
    match error.kind {
        notify::ErrorKind::Io(error) => io_error("watch", path, error),
        notify::ErrorKind::PathNotFound => {
            FsError::with_cause(FsErrorCode::NotFound, "watch path missing", error)
        }
        _ => FsError::with_cause(
            FsErrorCode::IoError,
            "local filesystem watcher failed",
            error,
        ),
    }
}

pub(crate) fn open(
    target: &FsTarget,
    changed: FsWatchCallback,
    signal: &CancellationToken,
    shutdown: CancellationToken,
    permit: DetachedWritePermit,
) -> Result<FsWatchHandle, FsError> {
    check_cancelled(signal)?;
    let watched = target.key().as_path().to_owned();
    let directory = path::stat(target)?.is_some_and(|stat| stat.kind == FsEntryType::Directory);
    let root = if directory {
        watched.as_path()
    } else {
        watched.parent().unwrap_or(&watched)
    };
    let filter = watched.clone();
    let changes = Arc::new(Changes {
        ready: Notify::new(),
        error: Mutex::new(None),
    });
    let producer = changes.clone();
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        match event {
            Ok(event) if !affects(&filter, directory, &event) => return,
            Err(error) => *producer.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(error),
            Ok(_) => {}
        }
        producer.ready.notify_one();
    })
    .map_err(|error| watch_error(error, root))?;
    watcher
        .watch(root, RecursiveMode::NonRecursive)
        .map_err(|error| watch_error(error, root))?;
    check_cancelled(signal)?;
    if shutdown.is_cancelled() {
        return Err(FsError::new(
            FsErrorCode::Unavailable,
            "filesystem provider retired",
        ));
    }
    let closing = CancellationToken::new();
    let stop = closing.clone();
    let (finished, done) = watch::channel(false);
    let subscription = done.clone();
    tokio::spawn(async move {
        let _permit = permit;
        loop {
            tokio::select! {
                biased;
                _ = shutdown.cancelled() => break,
                _ = stop.cancelled() => break,
                _ = changes.ready.notified() => {}
            }
            let result = changes
                .error
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
                .map_or(Ok(()), |error| Err(watch_error(error, &watched)));
            let callback = changed.clone();
            let active = subscription.clone();
            if tokio::task::spawn_blocking(move || {
                ACTIVE_CALLBACK.sync_scope(active, || callback(result))
            })
            .await
            .is_err()
            {
                break;
            }
        }
        let _ = tokio::task::spawn_blocking(move || drop(watcher)).await;
        finished.send_replace(true);
    });
    Ok(FsWatchHandle::new(Subscription { closing, done }))
}
