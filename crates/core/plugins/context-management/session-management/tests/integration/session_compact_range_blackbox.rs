//! `compact-range` 的黑盒验证：真实插件栈里的模型请求、会话恢复、整段压缩、回退与区间压缩。
//!
//! 会话、转录、上下文、compact 与工具运行时都用真实实现，只有提示词和模型是测试替身；
//! 「重启」= 逆序卸载全部插件后在同一份配置根目录上重新挂载，只凭磁盘恢复。每个用例都断言
//! 真实模型请求里 `<message-id>msg-N</message-id>` 标签的位置与内容。

use crate::support;

use std::collections::BTreeSet;
use std::fs;
use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::{Duration, Instant};

use codeagent_plugin_agent_runtime::AgentRuntimePlugin;
use codeagent_plugin_session_state::SessionStatePlugin;
use codeagent_plugin_observability_service::{OperationRecordLimits, OperationRecordsHost};
use codeagent_plugin_session_management::ContextServiceSnapshot;
use codeagent_plugin_session_management::plugin::codeagent::compact::CompactPlugin;
use codeagent_plugin_session_management::plugin::codeagent::compact_range::{
    CompactRangeConfig, CompactRangePlugin,
};
use codeagent_plugin_tool_runtime::{
    ToolRuntimeHost, ToolRuntimeLimits, ToolRuntimeProviderPlugin,
};
use context_management_contracts::BoxFuture;
use context_management_contracts::session::{Message, MessageBlock, MessageExt, MessageId};
use context_management_contracts::session_management::compact::{
    CompactDirection, CompactEngine, CompactError, CompactRequest, CompactTrigger,
};
use context_management_contracts::session_management::service::compact::CompactService;
use cordis_plugin_sdk::sdk::PropertyContextExt;
use core_contracts::{AgentId, CallContext, CancellationToken, SessionId};
use tool_execution_contracts::{
    ToolAccessPolicy, ToolAuthority, ToolCall, ToolCallContext, ToolGateway, ToolName, ToolOutcome,
    ToolPreparation, ToolRuntimeService,
};

use support::loop_model::{AdapterCallLog, mount_recording_model};
use support::real_process::{
    Process, append, boot, create_session, first_request_labels, mount, request_message_ids,
    run_turn,
};

const SESSION_ID: &str = "7c1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";

/// 假引擎：固定返回一段摘要，用来驱动真实 compact 主流程。
struct FakeEngine;

impl CompactEngine for FakeEngine {
    fn compact<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _request: &'a context_management_contracts::context::RequestContext,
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
        Box::pin(async { Ok("<summary>condensed history</summary>".to_owned().into()) })
    }
}

/// 在进程里挂上区间压缩（工具运行时缺席，只注入 id 标签与 guidance）。
async fn mount_range(process: &mut Process) {
    mount(process, SessionStatePlugin, ()).await;
    mount(process, CompactRangePlugin, CompactRangeConfig::enabled()).await;
}

/// 挂上真实工具运行时，再挂区间压缩：工具注册到同一个根作用域。
async fn mount_range_with_tool(process: &mut Process) -> Arc<ToolAuthority> {
    let authority = Arc::new(ToolAuthority::new());
    let limits = {
        let n = |value| NonZeroUsize::new(value).unwrap();
        ToolRuntimeLimits {
            max_json_depth: n(32),
            cancellation_poll: Duration::from_millis(2),
            progress_interval: Duration::from_millis(20),
            governance_timeout: Some(Duration::from_secs(2)),
        }
    };
    let recorder = {
        let n = |value| NonZeroUsize::new(value).unwrap();
        OperationRecordsHost::new(OperationRecordLimits {
            max_operations: n(256),
            max_active: n(128),
            max_marks: n(32),
            max_query: n(256),
            max_storage_bytes: n(4 * 1024 * 1024),
        })
        .unwrap()
        .recorder()
    };
    let host = Arc::new(
        ToolRuntimeHost::new(
            Arc::clone(&authority),
            limits,
            tokio::runtime::Handle::current(),
            recorder,
        )
        .unwrap(),
    );
    mount(process, SessionStatePlugin, ()).await;
    mount(process, ToolRuntimeProviderPlugin, host).await;
    mount(
        process,
        CompactRangePlugin,
        CompactRangeConfig::enabled().with_tool_scope(Some(authority.root_scope())),
    )
    .await;
    authority
}

/// 通过真实工具运行时调用一次 `range-compress`。
async fn call_range_compress(
    process: &Process,
    authority: &ToolAuthority,
    session_id: &SessionId,
    tool_message_id: &str,
    start_id: &str,
    end_id: &str,
) -> serde_json::Value {
    let service = process
        .root
        .service_snapshot::<ToolRuntimeService>()
        .expect("the tool runtime publishes its service");
    let caller = authority
        .caller(
            AgentId::new("agent".to_owned()),
            session_id.clone(),
            Vec::new(),
        )
        .expect("the caller identity is minted");
    let access = ToolAccessPolicy::new(caller, authority.root_scope(), None, BTreeSet::new())
        .expect("the access policy is valid");
    let mut request = CallContext::new(
        "request".into(),
        "trace".into(),
        Instant::now() + Duration::from_secs(10),
        "alice".into(),
    );
    request.session_id = Some(session_id.clone());
    request.tool_message_id = Some(tool_message_id.to_owned());
    let context = ToolCallContext::new(request, access).expect("the call context is valid");
    let call = ToolCall {
        call_id: core_contracts::ToolCallId::new("call-1"),
        name: ToolName::new("range-compress").expect("valid tool name"),
        arguments: serde_json::json!({
            "ranges": [{ "startId": start_id, "endId": end_id, "summary": "condensed first two" }]
        }),
    };
    let prepared = match service
        .prepare(call, context)
        .await
        .expect("the tool call is prepared")
    {
        ToolPreparation::Ready(prepared) => prepared,
        ToolPreparation::Finished(result) => match result.outcome() {
            Err(error) => panic!("the runtime rejected the call: {error}"),
            Ok(outcome) => panic!("the call finished during preparation: {outcome:?}"),
        },
    };
    let result = service.invoke(prepared).await.expect("the call completes");
    let Ok(ToolOutcome::Completed(completed)) = result.outcome() else {
        panic!("the tool did not complete: {:?}", result.outcome());
    };
    completed
        .clone()
        .structured
        .expect("range-compress returns structured output")
}

/// 模型请求里的 `<message-id>` 标签必须唯一且都使用 `msg-N` 形式。
fn assert_message_ids_are_unique(calls: &AdapterCallLog) {
    let ids = request_message_ids(calls);
    let unique: BTreeSet<_> = ids.iter().cloned().collect();
    assert_eq!(
        ids.len(),
        unique.len(),
        "message ids must be unique: {ids:?}"
    );
    assert!(
        ids.iter().all(|id| id.starts_with("msg-")),
        "every tag uses the msg-N form: {ids:?}"
    );
}

#[tokio::test]
async fn a_real_request_carries_message_ids_and_reassigns_them_after_a_restart() {
    let home = tempfile::tempdir().unwrap();
    let workspace = home.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let session_id = SessionId::from(SESSION_ID);

    // 进程 1：真实运行一轮，请求里三条历史消息与本次输入按会话顺序带 msg-N 标签。
    let calls = AdapterCallLog::default();
    let mut first = boot(home.path(), None).await;
    create_session(&first, &session_id, &workspace).await;
    append(&first, &session_id, support::user_message("m1", "first")).await;
    append(
        &first,
        &session_id,
        support::assistant_message("m2", "second"),
    )
    .await;
    append(&first, &session_id, support::user_message("m3", "third")).await;
    mount_range(&mut first).await;
    mount_recording_model(&first.root, &calls).await;
    mount(&mut first, AgentRuntimePlugin, None).await;
    run_turn(&first, &session_id, "hello").await;

    let labels = first_request_labels(&calls);
    assert_eq!(
        labels,
        [
            "user:first\n<message-id>msg-1</message-id>",
            "assistant:second\n<message-id>msg-2</message-id>",
            "user:third\n<message-id>msg-3</message-id>",
            "user:hello\n<message-id>msg-4</message-id>",
        ],
        "the real request carries msg-N tags in session order"
    );
    assert_message_ids_are_unique(&calls);
    first.shutdown().await;

    // 进程 2：只凭磁盘恢复，标签按恢复后的消息顺序重新编号，内容与顺序不变。
    let calls = AdapterCallLog::default();
    let mut second = boot(home.path(), None).await;
    mount_range(&mut second).await;
    mount_recording_model(&second.root, &calls).await;
    mount(&mut second, AgentRuntimePlugin, None).await;
    run_turn(&second, &session_id, "again").await;

    let labels = first_request_labels(&calls);
    assert_eq!(
        labels,
        [
            "user:first\n<message-id>msg-1</message-id>",
            "assistant:second\n<message-id>msg-2</message-id>",
            "user:third\n<message-id>msg-3</message-id>",
            "user:hello\n<message-id>msg-4</message-id>",
            "assistant:ok\n<message-id>msg-5</message-id>",
            "user:again\n<message-id>msg-6</message-id>",
        ],
        "after the restart the stored conversation keeps its order and is renumbered from msg-1"
    );
    assert_message_ids_are_unique(&calls);
    second.shutdown().await;
}

#[tokio::test]
async fn message_ids_stay_correct_after_compaction_and_restart() {
    let home = tempfile::tempdir().unwrap();
    let workspace = home.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let session_id = SessionId::from(SESSION_ID);

    let calls = AdapterCallLog::default();
    let mut first = boot(home.path(), None).await;
    create_session(&first, &session_id, &workspace).await;
    append(&first, &session_id, support::user_message("m1", "first")).await;
    append(
        &first,
        &session_id,
        support::assistant_message("m2", "second"),
    )
    .await;
    append(&first, &session_id, support::user_message("m3", "third")).await;
    append(
        &first,
        &session_id,
        support::assistant_message("m4", "fourth"),
    )
    .await;
    mount_range(&mut first).await;
    mount(&mut first, CompactPlugin, ()).await;
    let compact = first
        .root
        .reflect()
        .get::<CompactService>(cordis_plugin_sdk::ServiceVisibility::Published)
        .ok()
        .flatten()
        .expect("the compact service is published");
    // compact 的引擎请求经 context 组装；会话创建事件已让 context 登记了句柄。
    compact
        .api
        .register_engine(Box::new(FakeEngine))
        .expect("the engine is registered");
    let request = CompactRequest {
        operation_id: "op-compact".to_owned(),
        trigger: CompactTrigger::Manual,
        custom_instructions: None,
        message_id: None,
        direction: None,
        model: support::model_ref("test-model"),
        deadline: Instant::now() + Duration::from_secs(30),
        cancellation: CancellationToken::new(),
    };
    compact
        .api
        .request_compaction(&session_id, request)
        .await
        .expect("the compaction commits");
    mount_recording_model(&first.root, &calls).await;
    mount(&mut first, AgentRuntimePlugin, None).await;

    // 压缩后的一轮请求：只有摘要与新输入，原消息不再出现，摘要带 msg-1。
    run_turn(&first, &session_id, "after").await;
    let labels = first_request_labels(&calls);
    assert_eq!(
        labels,
        [
            "user:Compact summary\ncondensed history\n<message-id>msg-1</message-id>",
            "user:after\n<message-id>msg-2</message-id>",
        ],
        "after compaction the request carries the summary and the new prompt only"
    );
    assert_message_ids_are_unique(&calls);
    first.shutdown().await;

    // 进程 2：恢复出的是模型视图——压缩前消息不在视图里，边界后是摘要；编号从摘要重新开始。
    let calls = AdapterCallLog::default();
    let mut second = boot(home.path(), None).await;
    mount_range(&mut second).await;
    mount_recording_model(&second.root, &calls).await;
    mount(&mut second, AgentRuntimePlugin, None).await;
    run_turn(&second, &session_id, "again").await;
    let labels = first_request_labels(&calls);
    assert_eq!(
        labels,
        [
            "user:Compact summary\ncondensed history\n<message-id>msg-1</message-id>",
            "user:after\n<message-id>msg-2</message-id>",
            "assistant:ok\n<message-id>msg-3</message-id>",
            "user:again\n<message-id>msg-4</message-id>",
        ],
        "the restored model view starts at the summary and is renumbered from msg-1"
    );
    assert_message_ids_are_unique(&calls);
    second.shutdown().await;
}

#[tokio::test]
async fn message_ids_follow_a_rewind_before_and_after_a_restart() {
    let home = tempfile::tempdir().unwrap();
    let workspace = home.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let session_id = SessionId::from(SESSION_ID);

    let calls = AdapterCallLog::default();
    let mut first = boot(home.path(), None).await;
    create_session(&first, &session_id, &workspace).await;
    append(&first, &session_id, support::user_message("m1", "a")).await;
    append(&first, &session_id, support::user_message("m2", "b")).await;
    append(&first, &session_id, support::user_message("m3", "c")).await;
    first
        .sessions()
        .api
        .rewind_message(&session_id, MessageId("m2".into()), None)
        .await
        .expect("the session rewinds to m2");
    mount_range(&mut first).await;
    mount_recording_model(&first.root, &calls).await;
    mount(&mut first, AgentRuntimePlugin, None).await;
    run_turn(&first, &session_id, "after").await;

    let labels = first_request_labels(&calls);
    assert_eq!(
        labels,
        [
            "user:a\n<message-id>msg-1</message-id>",
            "user:after\n<message-id>msg-2</message-id>",
        ],
        "rewound messages do not appear in the request and do not consume ids"
    );
    assert_message_ids_are_unique(&calls);
    first.shutdown().await;

    let calls = AdapterCallLog::default();
    let mut second = boot(home.path(), None).await;
    mount_range(&mut second).await;
    mount_recording_model(&second.root, &calls).await;
    mount(&mut second, AgentRuntimePlugin, None).await;
    run_turn(&second, &session_id, "again").await;
    let labels = first_request_labels(&calls);
    assert_eq!(
        labels,
        [
            "user:a\n<message-id>msg-1</message-id>",
            "user:after\n<message-id>msg-2</message-id>",
            "assistant:ok\n<message-id>msg-3</message-id>",
            "user:again\n<message-id>msg-4</message-id>",
        ],
        "the restored rewound conversation is renumbered in view order"
    );
    assert_message_ids_are_unique(&calls);
    second.shutdown().await;
}

#[tokio::test]
async fn range_compression_rewrites_the_next_real_request() {
    let home = tempfile::tempdir().unwrap();
    let workspace = home.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let session_id = SessionId::from(SESSION_ID);

    let calls = AdapterCallLog::default();
    let mut process = boot(home.path(), None).await;
    create_session(&process, &session_id, &workspace).await;
    append(
        &process,
        &session_id,
        support::user_message("m1", "first block"),
    )
    .await;
    append(
        &process,
        &session_id,
        support::assistant_message("m2", "second block"),
    )
    .await;
    append(&process, &session_id, support::user_message("m3", "third")).await;
    // 发起本次工具调用的 assistant 消息：区间必须排在它之前。
    append(
        &process,
        &session_id,
        support::message(
            "m4",
            Message::Assistant,
            vec![MessageBlock::ToolUse {
                id: core_contracts::ToolCallId::new("call-range"),
                name: "range-compress".to_owned(),
                input: serde_json::json!({}),
            }],
        ),
    )
    .await;
    let authority = mount_range_with_tool(&mut process).await;
    mount_recording_model(&process.root, &calls).await;
    mount(&mut process, AgentRuntimePlugin, None).await;

    // 先跑一轮，让模型看到 msg-N 标签；随后用第一、二条消息的标签做区间压缩。
    run_turn(&process, &session_id, "warm").await;
    let labels = first_request_labels(&calls);
    assert_eq!(
        labels,
        [
            "user:first block\n<message-id>msg-1</message-id>",
            "assistant:second block\n<message-id>msg-2</message-id>",
            "user:third\n<message-id>msg-3</message-id>",
            // 本轮调用的 assistant 消息只有工具调用块：不注入标签也不占编号；
            // 未配对调用由 context 在请求里补一条“tool result lost”的错误结果。
            "assistant:[tool_use range-compress]",
            "user:[tool_result call-range tool result lost]",
            "user:warm\n<message-id>msg-4</message-id>",
        ],
        "the warm-up request exposes the ids used by the tool"
    );

    let result =
        call_range_compress(&process, &authority, &session_id, "m4", "msg-1", "msg-2").await;
    assert_eq!(result["status"], "compressed", "{result:?}");
    assert_eq!(result["replacedMessages"], 2);
    let live = process
        .sessions()
        .api
        .get_session_messages(&session_id, None)
        .expect("the session view is readable")
        .messages;
    assert!(
        !live.iter().any(|message| {
            message
                .conversation()
                .is_some_and(|body| format!("{:?}", body.content).contains("first block"))
        }),
        "the compressed messages are gone from the live view"
    );

    // 下一轮真实请求：摘要代替被压缩的两条消息，其余内容与标签保持可用。
    calls.lock().unwrap().clear();
    run_turn(&process, &session_id, "next").await;
    let labels = first_request_labels(&calls);
    assert!(
        !labels
            .iter()
            .any(|label| label.contains("first block") || label.contains("second block")),
        "the compressed originals must not reach the model: {labels:?}"
    );
    assert!(
        labels
            .iter()
            .any(|label| label.contains("Compressed range\ncondensed first two")),
        "the summary must replace the compressed range: {labels:?}"
    );
    assert!(
        labels.iter().any(|label| label.contains("third")),
        "messages outside the range must stay: {labels:?}"
    );
    assert_message_ids_are_unique(&calls);
    process.shutdown().await;
}
