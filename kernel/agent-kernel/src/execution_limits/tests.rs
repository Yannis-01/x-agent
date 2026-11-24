//! 验证取消信号和有副作用调用退场之间的顺序。

use super::*;
use tokio::sync::oneshot;

#[tokio::test]
async fn effectful_guard_signals_cancellation_and_waits_for_actual_exit() {
    let parent = CancellationToken::new();
    let task_parent = parent.clone();
    let call = CallContext::new(
        "request".into(),
        "trace".into(),
        Instant::now() + Duration::from_secs(5),
        "subject".into(),
    );
    let (started, begin) = oneshot::channel();
    let (release, finish) = oneshot::channel();
    let dispatch = tokio::spawn(async move {
        guarded_call_until_complete(&task_parent, &call, |context| async move {
            started
                .send(context.cancellation_token)
                .unwrap_or_else(|_| unreachable!());
            finish.await.unwrap();
            Ok(())
        })
        .await
    });
    let token = begin.await.unwrap();
    parent.cancel();
    tokio::time::timeout(Duration::from_secs(1), async {
        while !token.is_cancelled() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .unwrap();
    assert!(!dispatch.is_finished());
    release.send(()).unwrap();
    assert_eq!(dispatch.await.unwrap(), Err(ErrorCategory::Cancelled));
}
