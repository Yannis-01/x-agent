//! 压缩提交区间：接管结果用 `replace_until` 钉住生成时的最后一条消息，期间追加的消息保留；
//! 钉住的终点已不在区间时按区间错误结束，不静默扩大到最新终点。

use crate::support;

use std::sync::Arc;
use std::time::{Duration, Instant};

use codeagent_plugin_session_management::plugin::codeagent::compact::CompactPlugin;
use context_management_contracts::session::MessageExt;
use context_management_contracts::session::{Message, MessageId};
use context_management_contracts::session_management::compact::{
    CompactManualRequestedDecision, CompactRequest, CompactResultOrigin, CompactTrigger,
    CompactionFailure, CompactionResult,
};
use context_management_contracts::session_management::service::compact::{
    CompactManualRequestedEvent, CompactService,
};
use cordis_plugin_sdk::sdk::FunctionPlugin;
use cordis_plugin_sdk::{
    CallbackError, Context, Listener, ListenerOptions, PluginRunContext, ResourceError, Runtime,
};
use core_contracts::{CancellationToken, SessionId};

const SESSION: &str = "session";

/// 手动压缩接管的测试用例：监听按它构造每次的决策（决策类型没有 `Clone`）。
#[derive(Clone)]
enum ManualCase {
    /// 已接管并生成摘要；`replace_until` 钉住给定消息（会话里可能不存在，用于覆盖区间错误）。
    Taken { replace_until: String },
    /// 已接管但未成功。
    Failed { error_code: String, reason: String },
}

impl ManualCase {
    fn decision(&self) -> CompactManualRequestedDecision {
        match self {
            ManualCase::Taken { replace_until } => {
                CompactManualRequestedDecision::UseCompactionResult(Box::new(takeover_result(
                    MessageId(replace_until.clone()),
                )))
            }
            ManualCase::Failed { error_code, reason } => {
                CompactManualRequestedDecision::TakeoverFailed {
                    error_code: error_code.clone(),
                    reason: reason.clone(),
                }
            }
        }
    }
}

/// 挂一个 `compact/manual-requested` 决策监听，按用例返回固定的决策。
async fn mount_manual_decision(root: &Context, case: ManualCase) {
    root.plugin(
        FunctionPlugin::new(
            "test.manual-requested",
            move |run: PluginRunContext, _: Arc<()>| {
                let case = case.clone();
                async move {
                    run.on(Listener::<CompactManualRequestedEvent>::around(
                        move |_, _args, _next| {
                            let decision = case.decision();
                            Box::pin(async move { Ok::<_, CallbackError>(decision) })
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
}

/// 挂载会话桩与压缩插件，返回运行时、根上下文与会话桩；会话含 `messages` 指定的消息。
async fn harness(messages: Vec<Message>) -> (Runtime, Context, Arc<support::FakeSession>) {
    let (runtime, root) = support::runtime();
    let session = Arc::new(support::FakeSession::new());
    let session_id = SessionId::from(SESSION);
    session.register(&session_id);
    session.set_messages(messages);
    root.plugin(support::FakeSessionPlugin, Arc::clone(&session))
        .await
        .unwrap();
    root.plugin(codeagent_plugin_session_state::SessionStatePlugin, ()).await.unwrap();
    root.plugin(CompactPlugin, ()).await.unwrap();
    (runtime, root, session)
}

/// 两轮对话：`m1`（用户）、`m2`（助手）。
fn two_messages() -> Vec<Message> {
    vec![
        support::user_message("m1", "hello"),
        support::assistant_message("m2", "hi"),
    ]
}

/// 手动压缩请求：触发来源为手动、不带定向区间。
fn request() -> CompactRequest {
    CompactRequest {
        operation_id: "op".to_owned(),
        trigger: CompactTrigger::Manual,
        custom_instructions: None,
        message_id: None,
        direction: None,
        model: support::model_ref("model-a"),
        deadline: Instant::now() + Duration::from_secs(30),
        cancellation: CancellationToken::new(),
    }
}

/// 被接管的手动压缩结果：`replace_until` 由调用方给出，票据字段按契约保持不填。
fn takeover_result(replace_until: MessageId) -> CompactionResult {
    CompactionResult {
        boundary_marker: support::compact_boundary("compact-boundary-takeover"),
        summary_messages: vec![support::user_message(
            "compact-summary-takeover",
            "takeover summary",
        )],
        attachments: Vec::new(),
        hook_results: Vec::new(),
        replace_until: Some(replace_until),
        pre_compact_token_count: 0_u64,
        post_compact_token_count: 0_u64,
        true_post_compact_token_count: 0_u64,
        summary_output_tokens: 0_u64,
        trigger: CompactTrigger::Manual,
        messages_summarized: 0_u32,
        direction: None,
        raw_summary: "takeover summary".to_owned(),
        commit_ticket: None,
        origin: CompactResultOrigin::Engine,
    }
}

/// 以手动触发提交一次压缩，成功时返回回执的摘要正文。
async fn commit(root: &Context) -> Result<String, CompactionFailure> {
    let service = root.get::<CompactService>().unwrap();
    let session_id = SessionId::from(SESSION);
    service
        .call_async(move |service, _| async move {
            service.api.request_compaction(&session_id, request()).await
        })
        .await
        .unwrap()
        .map(|committed| committed.summary_text)
}

/// 钉住的终点在区间内：只替换到它为止，之后追加的消息原样保留。
#[tokio::test]
async fn takeover_result_pins_replace_end_and_preserves_later_messages() {
    // 生成摘要时的快照只到 m2；m3 是摘要生成期间追加的消息。
    let (_runtime, root, session) = harness(vec![
        support::user_message("m1", "hello"),
        support::assistant_message("m2", "hi"),
        support::user_message("m3", "appended while summarizing"),
    ])
    .await;
    mount_manual_decision(
        &root,
        ManualCase::Taken {
            replace_until: "m2".to_owned(),
        },
    )
    .await;

    commit(&root).await.expect("锚点在区间内时应提交成功");

    let messages = session.messages_snapshot();
    assert_eq!(messages.len(), 3, "只替换 m1..m2，m3 保留");
    assert!(matches!(messages[0], Message::CompactBoundary(_)));
    assert_eq!(messages[2].head().id.0, "m3");
}

/// 钉住的终点已不在区间内：按区间错误结束，不改写会话消息，也不静默扩大到最新终点。
#[tokio::test]
async fn takeover_result_with_missing_anchor_fails_without_writing() {
    let (_runtime, root, session) = harness(two_messages()).await;
    mount_manual_decision(
        &root,
        ManualCase::Taken {
            replace_until: "rewound-message".to_owned(),
        },
    )
    .await;

    let failure = commit(&root).await.expect_err("锚点缺失时不应提交");

    match failure {
        CompactionFailure::Failed { error, .. } => assert!(
            error.contains("compact replace anchor missing"),
            "失败应带可诊断的锚点缺失原因，实际为 {error}"
        ),
        CompactionFailure::Aborted { .. } => panic!("锚点缺失应记为失败而不是中止"),
    }
    let messages = session.messages_snapshot();
    assert_eq!(messages.len(), 2, "提交失败不应改写会话消息");
    assert_eq!(messages[0].head().id.0, "m1");
}

/// 接管失败（失败）：主流程直接结束，不回退默认路径调用压缩引擎。
#[tokio::test]
async fn takeover_failure_does_not_fall_back_to_the_engine() {
    let (_runtime, root, session) = harness(two_messages()).await;
    mount_manual_decision(
        &root,
        ManualCase::Failed {
            error_code: "compaction_failed".to_owned(),
            reason: "engine".to_owned(),
        },
    )
    .await;

    let failure = commit(&root).await.expect_err("接管失败应结束这次压缩");

    match failure {
        // 默认路径未注册引擎时的错误是 `no compaction engine registered`，这里的正文来自决策。
        CompactionFailure::Failed { error, .. } => assert_eq!(error, "Engine(\"engine\")"),
        CompactionFailure::Aborted { .. } => panic!("失败不应记为中止"),
    }
    assert_eq!(session.messages_snapshot().len(), 2);
}

/// 接管失败（中止）：错误码为 `aborted` 时以中止结束这次压缩。
#[tokio::test]
async fn takeover_abort_maps_to_aborted_failure() {
    let (_runtime, root, session) = harness(two_messages()).await;
    mount_manual_decision(
        &root,
        ManualCase::Failed {
            error_code: "aborted".to_owned(),
            reason: "aborted".to_owned(),
        },
    )
    .await;

    let failure = commit(&root).await.expect_err("接管中止应结束这次压缩");

    assert!(
        matches!(failure, CompactionFailure::Aborted { .. }),
        "错误码为 aborted 时应记为中止"
    );
    assert_eq!(session.messages_snapshot().len(), 2);
}
