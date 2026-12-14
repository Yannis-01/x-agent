//! 压缩提交票据与手动接管失败取值：票据核对在提交循环内生效，接管失败不回退默认路径。

use crate::support;

use std::sync::Arc;
use std::time::{Duration, Instant};

use codeagent_plugin_session_management::plugin::codeagent::compact::CompactPlugin;
use context_management_contracts::session::MessageExt;
use context_management_contracts::session::{CommitTicket, Message, MessageRevision};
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
    /// 已接管并生成摘要，票据目标修订号取给定值。
    Taken { target_revision: String },
    /// 已接管但未成功。
    Failed { error_code: String, reason: String },
}

impl ManualCase {
    fn decision(&self) -> CompactManualRequestedDecision {
        match self {
            ManualCase::Taken { target_revision } => {
                CompactManualRequestedDecision::UseCompactionResult(Box::new(takeover_result(
                    MessageRevision {
                        revision_id: target_revision.clone(),
                    },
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

/// 挂载会话桩与压缩插件，返回运行时、根上下文与会话桩。
async fn harness() -> (Runtime, Context, Arc<support::FakeSession>) {
    let (runtime, root) = support::runtime();
    let session = Arc::new(support::FakeSession::new());
    let session_id = SessionId::from(SESSION);
    session.register(&session_id);
    session.set_messages(vec![
        support::user_message("m1", "hello"),
        support::assistant_message("m2", "hi"),
    ]);
    root.plugin(support::FakeSessionPlugin, Arc::clone(&session))
        .await
        .unwrap();
    root.plugin(CompactPlugin, ()).await.unwrap();
    (runtime, root, session)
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

/// 被接管的手动压缩结果：票据目标修订号由调用方给出。
fn takeover_result(target: MessageRevision) -> CompactionResult {
    CompactionResult {
        boundary_marker: support::compact_boundary("compact-boundary-takeover"),
        summary_messages: vec![support::user_message(
            "compact-summary-takeover",
            "takeover summary",
        )],
        attachments: Vec::new(),
        hook_results: Vec::new(),
        replace_until: None,
        pre_compact_token_count: 0_u64,
        post_compact_token_count: 0_u64,
        true_post_compact_token_count: 0_u64,
        trigger: CompactTrigger::Manual,
        messages_summarized: 0_u32,
        direction: None,
        raw_summary: "takeover summary".to_owned(),
        commit_ticket: Some(CommitTicket {
            operation_id: "takeover".to_owned(),
            target_revision: target,
        }),
        origin: CompactResultOrigin::Engine,
    }
}

/// 会话当前修订号：用于构造与之一致或过期的票据。
fn current_revision(session: &support::FakeSession) -> String {
    session.revision().to_string()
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

/// 票据目标修订号与会话修订一致时提交成功。
#[tokio::test]
async fn takeover_result_with_matching_ticket_commits() {
    let (_runtime, root, session) = harness().await;
    let revision = current_revision(&session);
    mount_manual_decision(
        &root,
        ManualCase::Taken {
            target_revision: revision,
        },
    )
    .await;

    commit(&root).await.expect("票据一致时应提交成功");

    let messages = session.messages_snapshot();
    assert_eq!(messages.len(), 2);
    assert!(matches!(messages[0], Message::CompactBoundary(_)));
}

/// 摘要生成之后会话有新消息写入：票据过期，提交以可诊断错误结束，会话消息不变。
#[tokio::test]
async fn takeover_result_with_stale_ticket_fails_without_writing() {
    let (_runtime, root, session) = harness().await;
    // 生成摘要时的修订；随后会话又写入，提交时读到的修订已不同。
    let stale = current_revision(&session);
    session.set_messages(vec![
        support::user_message("m1", "hello"),
        support::assistant_message("m2", "hi"),
        support::user_message("m3", "new message"),
    ]);
    mount_manual_decision(
        &root,
        ManualCase::Taken {
            target_revision: stale,
        },
    )
    .await;

    let failure = commit(&root).await.expect_err("票据过期时不应提交");

    match failure {
        CompactionFailure::Failed { error, .. } => assert!(
            error.contains("CommitTicketMismatch"),
            "失败应带可诊断的票据不一致原因，实际为 {error}"
        ),
        CompactionFailure::Aborted { .. } => panic!("票据过期应记为失败而不是中止"),
    }
    let messages = session.messages_snapshot();
    assert_eq!(messages.len(), 3, "提交失败不应改写会话消息");
    assert_eq!(messages[2].head().id.0, "m3");
}

/// 接管失败（失败）：主流程直接结束，不回退默认路径调用压缩引擎。
#[tokio::test]
async fn takeover_failure_does_not_fall_back_to_the_engine() {
    let (_runtime, root, session) = harness().await;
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
    let (_runtime, root, session) = harness().await;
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
