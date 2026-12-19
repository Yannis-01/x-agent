//! 压缩在引擎阶段失败或被取消时的 `post/compact`：`pre/compact` 已经发布，主流程在返回错误前
//! 同样发布一次带失败原因的 `post/compact`，订阅方据此收到成对的收尾。

use super::*;
use context_management_contracts::session_management::compact::CompactionFailure;
use std::sync::atomic::{AtomicUsize, Ordering};

/// 固定返回某个错误的压缩引擎，并记下被调用的次数。
struct FailingEngine {
    error: CompactError,
    calls: Arc<AtomicUsize>,
}

impl CompactEngine for FailingEngine {
    fn compact<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _request: &'a RequestContext,
        _instructions: Option<String>,
        _direction: Option<CompactDirection>,
        _message_id: Option<MessageId>,
    ) -> BoxFuture<
        'a,
        Result<
            context_management_contracts::session_management::compact::CompactSummary,
            CompactError,
        >,
    > {
        let error = self.error.clone();
        let calls = Arc::clone(&self.calls);
        Box::pin(async move {
            calls.fetch_add(1_usize, Ordering::SeqCst);
            Err(error)
        })
    }
}

/// 迟迟不返回的引擎：摘要生成停在引擎一侧，直到 future 被丢弃。
struct SlowEngine {
    calls: Arc<AtomicUsize>,
}

impl CompactEngine for SlowEngine {
    fn compact<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _request: &'a RequestContext,
        _instructions: Option<String>,
        _direction: Option<CompactDirection>,
        _message_id: Option<MessageId>,
    ) -> BoxFuture<
        'a,
        Result<
            context_management_contracts::session_management::compact::CompactSummary,
            CompactError,
        >,
    > {
        let calls = Arc::clone(&self.calls);
        Box::pin(async move {
            calls.fetch_add(1_usize, Ordering::SeqCst);
            std::future::pending().await
        })
    }
}

/// 一次 `post/compact` 发布里这些用例关心的载荷字段。
#[derive(Clone, Debug, PartialEq, Eq)]
struct Seen {
    failure: Option<CompactError>,
    summary_len: usize,
    summary_text_len: usize,
    messages_summarized: u32,
}

/// 挂好会话、上下文、compact 与 `post/compact` 记录的测试栈。
struct Harness {
    /// cordis 运行时，测试结束前必须一直持有。
    _runtime: cordis_plugin_sdk::Runtime,
    root: cordis_plugin_sdk::Context,
    session: Arc<support::FakeSession>,
    session_id: SessionId,
    service: cordis_plugin_sdk::ServiceRef<CompactService>,
    seen: Arc<Mutex<Vec<Seen>>>,
}

/// 挂一个记录载荷字段的 `post/compact` 监听；它把事件原样交给下游。
async fn mount_post_recorder(root: &cordis_plugin_sdk::Context) -> Arc<Mutex<Vec<Seen>>> {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&seen);
    root.plugin(
        FunctionPlugin::new(
            "test.post-compact-recorder",
            move |run: PluginRunContext, _: Arc<()>| {
                let record = Arc::clone(&record);
                async move {
                    run.on(Listener::<CompactPostCompactEvent>::around(
                        move |_, payload, next| {
                            let record = Arc::clone(&record);
                            Box::pin(async move {
                                record.lock().unwrap().push(Seen {
                                    failure: payload.failure.clone(),
                                    summary_len: payload.summary.len(),
                                    summary_text_len: payload.summary_text.len(),
                                    messages_summarized: payload.candidate.messages_summarized,
                                });
                                next.run(payload).await
                            })
                        },
                    )
                    .options(ListenerOptions::global()))?;
                    Ok::<_, ResourceError>(())
                }
            },
        ),
        (),
    )
    .await
    .unwrap();
    seen
}

async fn mount_harness() -> Harness {
    let (runtime, root) = support::runtime();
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
    let seen = mount_post_recorder(&root).await;
    Harness {
        _runtime: runtime,
        root,
        session,
        session_id,
        service,
        seen,
    }
}

/// 给 compact 服务注册引擎。
fn register_engine(harness: &Harness, engine: Box<dyn CompactEngine>) {
    harness
        .service
        .call(|service, _| service.api.register_engine(engine))
        .unwrap()
        .unwrap();
}

/// 发起一次压缩并等待它结束。
async fn ask(
    service: cordis_plugin_sdk::ServiceRef<CompactService>,
    session_id: &SessionId,
    request: CompactRequest,
) -> Result<CompactionCommitted, CompactionFailure> {
    let session_id = session_id.clone();
    service
        .call_async(move |service, _| async move {
            service.api.request_compaction(&session_id, request).await
        })
        .await
        .unwrap()
}

/// 引擎返回 `Engine("model unavailable")` 时各用例共用的引擎。
fn unavailable_engine(calls: Arc<AtomicUsize>) -> Box<dyn CompactEngine> {
    Box::new(FailingEngine {
        error: CompactError::Engine("model unavailable".to_owned()),
        calls,
    })
}

/// 等到 `predicate` 成立；超时视为失败。
async fn wait_until(predicate: impl Fn() -> bool) {
    tokio::time::timeout(Duration::from_secs(5_u64), async {
        while !predicate() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the engine should be called");
}

#[tokio::test]
async fn engine_failure_publishes_post_compact_with_the_failure() {
    let harness = mount_harness().await;
    register_engine(&harness, unavailable_engine(Arc::default()));

    let outcome = ask(
        harness.service.clone(),
        &harness.session_id,
        compact_request(),
    )
    .await;

    assert!(
        matches!(outcome, Err(CompactionFailure::Failed { .. })),
        "{outcome:?}"
    );
    assert_eq!(
        *harness.seen.lock().unwrap(),
        vec![Seen {
            failure: Some(CompactError::Engine("model unavailable".to_owned())),
            summary_len: 0_usize,
            summary_text_len: 0_usize,
            messages_summarized: 0_u32,
        }]
    );
    // 失败的压缩不改写会话。
    assert_eq!(harness.session.messages_snapshot().len(), 2_usize);
}

#[tokio::test]
async fn cancelling_the_request_token_publishes_post_compact_as_aborted() {
    let harness = mount_harness().await;
    let calls = Arc::new(AtomicUsize::new(0_usize));
    register_engine(
        &harness,
        Box::new(SlowEngine {
            calls: Arc::clone(&calls),
        }),
    );
    let cancellation = CancellationToken::new();
    let request = CompactRequest {
        cancellation: cancellation.clone(),
        ..compact_request()
    };
    let compacting = {
        let service = harness.service.clone();
        let session_id = harness.session_id.clone();
        tokio::spawn(async move { ask(service, &session_id, request).await })
    };

    // 压缩已经停在摘要生成里，这时请求令牌被取消。
    wait_until(|| calls.load(Ordering::SeqCst) == 1_usize).await;
    cancellation.cancel();

    let outcome = tokio::time::timeout(Duration::from_secs(5_u64), compacting)
        .await
        .expect("a cancelled compaction must not wait for the engine")
        .unwrap();
    assert!(
        matches!(outcome, Err(CompactionFailure::Aborted { .. })),
        "{outcome:?}"
    );
    assert_eq!(
        *harness.seen.lock().unwrap(),
        vec![Seen {
            failure: Some(CompactError::Aborted),
            summary_len: 0_usize,
            summary_text_len: 0_usize,
            messages_summarized: 0_u32,
        }]
    );
    assert_eq!(harness.session.messages_snapshot().len(), 2_usize);
}

#[tokio::test]
async fn an_expired_deadline_publishes_post_compact_as_deadline_exceeded() {
    let harness = mount_harness().await;
    register_engine(
        &harness,
        Box::new(SlowEngine {
            calls: Arc::default(),
        }),
    );
    let request = CompactRequest {
        deadline: Instant::now() + Duration::from_millis(100_u64),
        ..compact_request()
    };

    let outcome = ask(harness.service.clone(), &harness.session_id, request).await;

    assert!(
        matches!(outcome, Err(CompactionFailure::Failed { .. })),
        "{outcome:?}"
    );
    assert_eq!(
        *harness.seen.lock().unwrap(),
        vec![Seen {
            failure: Some(CompactError::DeadlineExceeded),
            summary_len: 0_usize,
            summary_text_len: 0_usize,
            messages_summarized: 0_u32,
        }]
    );
    assert_eq!(harness.session.messages_snapshot().len(), 2_usize);
}

#[tokio::test]
async fn a_generated_candidate_publishes_post_compact_without_failure() {
    let harness = mount_harness().await;
    register_engine(
        &harness,
        Box::new(FakeEngine {
            seen_message_counts: Arc::default(),
        }),
    );

    let outcome = ask(
        harness.service.clone(),
        &harness.session_id,
        compact_request(),
    )
    .await;

    assert!(outcome.is_ok(), "{outcome:?}");
    let seen = harness.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1_usize);
    assert_eq!(seen[0].failure, None);
    assert_eq!(seen[0].messages_summarized, 2_u32);
    assert!(seen[0].summary_len > 0_usize);
}

#[tokio::test]
async fn decisions_on_a_failed_post_compact_are_ignored() {
    let harness = mount_harness().await;
    mount_post_decision(
        &harness.root,
        PostCompactDecision {
            action: DecisionAction::Abort,
            result_override: Some(provided_result(
                "override",
                "override-summary",
                "override text",
            )),
            autocontinue_enabled: false,
        },
    )
    .await;
    register_engine(&harness, unavailable_engine(Arc::default()));

    let outcome = ask(
        harness.service.clone(),
        &harness.session_id,
        compact_request(),
    )
    .await;

    assert!(
        matches!(outcome, Err(CompactionFailure::Failed { .. })),
        "{outcome:?}"
    );
    // 订阅方给出的替换结果没有被写入会话。
    let messages = harness.session.messages_snapshot();
    assert_eq!(messages.len(), 2_usize);
    assert!(
        messages
            .iter()
            .all(|message| !matches!(message, Message::CompactBoundary(_)))
    );
}

#[tokio::test]
async fn a_failing_failure_publication_does_not_mask_the_engine_error() {
    let harness = mount_harness().await;
    harness
        .root
        .plugin(
            FunctionPlugin::new(
                "test.post-compact-failing",
                |run: PluginRunContext, _: Arc<()>| async move {
                    run.on(
                        Listener::<CompactPostCompactEvent>::around(|_, _payload, _next| {
                            Box::pin(async {
                                Err::<PostCompactDecision, CallbackError>(CallbackError::new(
                                    "subscriber failed",
                                ))
                            })
                        })
                        .options(ListenerOptions::global()),
                    )?;
                    Ok::<_, ResourceError>(())
                },
            ),
            (),
        )
        .await
        .unwrap();
    register_engine(&harness, unavailable_engine(Arc::default()));

    let outcome = ask(
        harness.service.clone(),
        &harness.session_id,
        compact_request(),
    )
    .await;

    match outcome {
        Err(CompactionFailure::Failed { error, .. }) => {
            assert_eq!(error, "Engine(\"model unavailable\")");
        }
        other => panic!("expected a failed compaction, got {other:?}"),
    }
}

#[tokio::test]
async fn a_pre_compact_abort_publishes_no_post_compact() {
    let harness = mount_harness().await;
    mount_pre_decision(
        &harness.root,
        PreCompactDecision {
            action: DecisionAction::Abort,
            custom_instructions_override: None,
            provided_result: None,
        },
    )
    .await;
    let calls = Arc::new(AtomicUsize::new(0_usize));
    register_engine(&harness, unavailable_engine(Arc::clone(&calls)));

    let outcome = ask(
        harness.service.clone(),
        &harness.session_id,
        compact_request(),
    )
    .await;

    assert!(
        matches!(outcome, Err(CompactionFailure::Aborted { .. })),
        "{outcome:?}"
    );
    assert!(harness.seen.lock().unwrap().is_empty());
    assert_eq!(calls.load(Ordering::SeqCst), 0_usize);
}
