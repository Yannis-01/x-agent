//! 压缩主流程对请求令牌的响应：引擎迟迟不给出摘要时令牌被取消，主流程以中止结束，
//! 不再等待引擎，也不改写会话。compact-auto 在 Run 被受理中止时正是靠这一点结束在途压缩。

use super::*;
use context_management_contracts::session_management::compact::CompactionFailure;
use std::sync::atomic::{AtomicBool, Ordering};

/// 迟迟不给出摘要的引擎：摘要生成停在模型一侧，直到 future 被丢弃。
struct PendingEngine {
    /// 引擎是否已被调用。
    called: Arc<AtomicBool>,
}

impl CompactEngine for PendingEngine {
    fn compact<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _request: &'a RequestContext,
        _instructions: Option<String>,
        _direction: Option<CompactDirection>,
        _message_id: Option<context_management_contracts::session::MessageId>,
    ) -> BoxFuture<
        'a,
        Result<
            context_management_contracts::session_management::compact::CompactSummary,
            CompactError,
        >,
    > {
        self.called.store(true, Ordering::SeqCst);
        Box::pin(std::future::pending())
    }
}

/// 等到 `predicate` 成立；超时视为失败。
async fn wait_until(predicate: impl Fn() -> bool) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !predicate() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the engine should be called");
}

#[tokio::test]
async fn cancelling_the_request_token_aborts_without_waiting_for_the_engine() {
    let (_runtime, root) = support::runtime();
    let session = Arc::new(support::FakeSession::new());
    let session_id = SessionId::from("session");
    session.register(&session_id);
    session.set_messages(vec![
        support::message(
            "m1",
            Message::User,
            vec![MessageBlock::Text {
                text: "hello".to_owned(),
            }],
        ),
        support::message(
            "m2",
            Message::Assistant,
            vec![MessageBlock::Text {
                text: "hi".to_owned(),
            }],
        ),
    ]);
    root.plugin(support::FakeSessionPlugin, session.clone())
        .await
        .unwrap();
    mount_context(&root).await;
    root.plugin(codeagent_plugin_session_state::SessionStatePlugin, ()).await.unwrap();
    root.plugin(CompactPlugin, ()).await.unwrap();

    let service = root.get::<CompactService>().unwrap();
    let called = Arc::new(AtomicBool::new(false));
    service
        .call(|service, _| {
            service.api.register_engine(Box::new(PendingEngine {
                called: Arc::clone(&called),
            }))
        })
        .unwrap()
        .unwrap();
    let cancellation = CancellationToken::new();
    let request = CompactRequest {
        trigger: CompactTrigger::Auto,
        cancellation: cancellation.clone(),
        ..compact_request()
    };
    let compacting = {
        let service = service.clone();
        let session_id = session_id.clone();
        tokio::spawn(async move {
            service
                .call_async(move |service, _| async move {
                    service.api.request_compaction(&session_id, request).await
                })
                .await
                .unwrap()
        })
    };

    // 压缩已经停在摘要生成里，这时请求令牌被取消。
    wait_until(|| called.load(Ordering::SeqCst)).await;
    cancellation.cancel();

    let outcome = tokio::time::timeout(Duration::from_secs(5), compacting)
        .await
        .expect("a cancelled compaction must not wait for the engine")
        .unwrap();
    assert!(
        matches!(outcome, Err(CompactionFailure::Aborted { .. })),
        "{outcome:?}"
    );
    // 中止的压缩不改写会话。
    assert_eq!(session.messages_snapshot().len(), 2);
}
