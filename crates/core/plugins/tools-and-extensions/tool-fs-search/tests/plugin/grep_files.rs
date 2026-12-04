//! Real FS admission/drain controls, before any search process can be created.
use crate::grep_support as support;
use codeagent_plugin_tool_fs_search::*;
use core_contracts::*;
use std::{future::Future, sync::Arc, task::Poll, time::Duration};
use tool_execution_contracts::*;

struct BlockingQueue(Option<std::sync::mpsc::Sender<()>>);
impl BlockingQueue {
    async fn new() -> Self {
        let (started, start) = tokio::sync::oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        tokio::task::spawn_blocking(move || {
            let _ = started.send(());
            let _ = wait.recv();
        });
        start.await.unwrap();
        Self(Some(release))
    }
    fn release(mut self) {
        let _ = self.0.take().unwrap().send(());
    }
}
impl Drop for BlockingQueue {
    fn drop(&mut self) {
        if let Some(release) = self.0.take() {
            let _ = release.send(());
        }
    }
}

#[test]
fn filesystem_observation_controls_keep_the_actual_worker_in_the_retirement_drain() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap()
        .block_on(async {
            // Explicit caller cancel, deadline, tool generation close, FS close,
            // and caller Drop all retain the real admitted blocking operation.
            for mode in 0..5 {
                let f = support::Fixture::new().await;
                let query = f.query(
                    f.main.clone(),
                    GrepMode::FilesWithMatches(GrepPage::default()),
                );
                let mut options = f.options.clone();
                if mode == 1 {
                    options.timeout = Duration::from_millis(20);
                }
                let engine = f.configured_engine(options);
                let gate = Arc::new(tokio::sync::Notify::new());
                *f.fs.gate.lock().unwrap() = Some(gate.clone());
                let blocked = BlockingQueue::new().await;
                let context = f.context();
                let generation = f.generation.clone();
                let mut waiting = Box::pin(engine.execute(query, &context, &generation));
                std::future::poll_fn(|cx| {
                    assert!(waiting.as_mut().poll(cx).is_pending());
                    Poll::Ready(())
                })
                .await;
                match mode {
                    0 => f.context().request().cancellation_token.cancel(),
                    1 => tokio::time::sleep(Duration::from_millis(30)).await,
                    2 => {
                        assert!(
                            f.fs_fiber
                                .dispose()
                                .await
                                .unwrap()
                                .cleanup_failures
                                .is_empty()
                        );
                    }
                    _ => {}
                }
                let mut waiting = if mode == 4 {
                    drop(waiting);
                    None
                } else {
                    Some(waiting)
                };
                let mut retirement = Box::pin(f.fs_fiber.dispose());
                let early = tokio::select! {
                    report = &mut retirement => Some(report),
                    () = tokio::time::sleep(Duration::from_millis(20)) => None,
                };
                let early_result = if let Some(waiting) = waiting.as_mut() {
                    std::future::poll_fn(|cx| {
                        Poll::Ready(match waiting.as_mut().poll(cx) {
                            Poll::Ready(result) => Some(result),
                            Poll::Pending => None,
                        })
                    })
                    .await
                } else {
                    None
                };
                let caller_returned_early = early_result.is_some();
                let retired_early = early.is_some();
                blocked.release();
                gate.notify_waiters();
                let result = match (waiting, early_result) {
                    (_, Some(result)) => Some(result),
                    (Some(waiting), None) => Some(waiting.await),
                    (None, None) => None,
                };
                let report = match early {
                    Some(report) => report.unwrap(),
                    None => retirement.as_mut().await.unwrap(),
                };
                drop(retirement);
                let original_cancelled = f.context().request().is_cancelled();
                let native = f.native.snapshot();
                f.close().await;

                assert!(
                    !retired_early,
                    "actual filesystem work still owns its permit"
                );
                assert!(
                    !caller_returned_early,
                    "explicit control must join the current FS call"
                );
                assert!(report.cleanup_failures.is_empty());
                assert_eq!(native.occupied, 0);
                assert_eq!(
                    native.released_total, 0,
                    "preflight cancellation cannot spawn rg"
                );
                assert_eq!(original_cancelled, mode == 0);
                match mode {
                    0 => assert!(matches!(result, Some(Err(ToolRuntimeError::Cancelled)))),
                    1 => assert!(matches!(result, Some(Err(ToolRuntimeError::Timeout)))),
                    2 | 3 => assert!(matches!(result, Some(Err(ToolRuntimeError::Unavailable)))),
                    _ => assert!(result.is_none()),
                }
            }
        });
}
