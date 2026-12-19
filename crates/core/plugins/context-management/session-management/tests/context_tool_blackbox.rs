//! `context` 请求组装的黑盒验证：正常对话与真实工具执行都经过完整插件栈。
//!
//! 会话、转录、上下文、agent-runtime 与工具运行时都用真实实现，只有提示词和模型是测试替身。
//! 两个场景守住回填的边界：没有工具调用时不得凭空出现 `ToolResult`；真实工具执行必须写入
//! 真实结果，不能被 `tool result lost` 替换。

mod support;

use std::fs;
use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::Duration;

use codeagent_plugin_agent_runtime::AgentRuntimePlugin;
use codeagent_plugin_observability_service::{OperationRecordLimits, OperationRecordsHost};
use codeagent_plugin_session_management::plugin::codeagent::compact_range::{
    CompactRangeConfig, CompactRangePlugin,
};
use codeagent_plugin_tool_runtime::{
    ToolRuntimeHost, ToolRuntimeLimits, ToolRuntimeProviderPlugin,
};
use context_management_contracts::session::{Message, MessageBlock, MessageExt};
use core_contracts::SessionId;
use model_access_contracts::inference::ContentBlock;
use tool_execution_contracts::ToolAuthority;

use support::loop_model::{AdapterCallLog, mount_block_model, mount_scripted_model};
use support::real_process::{Process, append, boot, create_session, labels, mount, run_turn};

const SESSION_ID: &str = "2f3a4b5c-6d7e-4890-a1b2-c3d4e5f6a7b8";

fn tool_runtime_host(authority: Arc<ToolAuthority>) -> Arc<ToolRuntimeHost> {
    let n = |value| NonZeroUsize::new(value).unwrap();
    let limits = ToolRuntimeLimits {
        max_json_depth: n(32),
        cancellation_poll: Duration::from_millis(2),
        progress_interval: Duration::from_millis(20),
        governance_timeout: Some(Duration::from_secs(2)),
    };
    let recorder = OperationRecordsHost::new(OperationRecordLimits {
        max_operations: n(256),
        max_active: n(128),
        max_marks: n(32),
        max_query: n(256),
        max_storage_bytes: n(4 * 1024 * 1024),
    })
    .unwrap()
    .recorder();
    Arc::new(
        ToolRuntimeHost::new(
            authority,
            limits,
            tokio::runtime::Handle::current(),
            recorder,
        )
        .unwrap(),
    )
}

async fn mount_range_tool(process: &mut Process) -> Arc<ToolAuthority> {
    let authority = Arc::new(ToolAuthority::new());
    let host = tool_runtime_host(Arc::clone(&authority));
    mount(process, ToolRuntimeProviderPlugin, host).await;
    mount(
        process,
        CompactRangePlugin,
        CompactRangeConfig::enabled().with_tool_scope(Some(authority.root_scope())),
    )
    .await;
    authority
}

/// 正常多轮对话：请求与会话里都不应出现工具结果，更不应出现回填的丢失结果。
#[tokio::test]
async fn normal_conversation_only_contains_its_own_messages() {
    let home = tempfile::tempdir().unwrap();
    let workspace = home.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let session_id = SessionId::from(SESSION_ID);
    let calls = AdapterCallLog::default();
    let mut process = boot(home.path(), None).await;
    create_session(&process, &session_id, &workspace).await;
    mount_block_model(&process.root, &calls).await;
    mount(
        &mut process,
        codeagent_plugin_session_state::SessionStatePlugin,
        (),
    )
    .await;
    mount(&mut process, AgentRuntimePlugin, None).await;

    run_turn(&process, &session_id, "first").await;
    run_turn(&process, &session_id, "second").await;

    {
        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 2, "two turns send two model requests");
        for call in calls.iter() {
            let labels = labels(&call.messages);
            assert!(
                !labels.iter().any(|label| label.contains("tool_result")),
                "a normal conversation has no tool result: {labels:?}"
            );
            assert!(
                !labels
                    .iter()
                    .any(|label| label.contains("tool result lost")),
                "a normal conversation never synthesizes a lost result: {labels:?}"
            );
        }
    }

    let messages = process
        .sessions()
        .api
        .get_session_messages(&session_id, None)
        .unwrap()
        .messages;
    assert!(
        !messages
            .iter()
            .any(|message| matches!(message, Message::Tool(_))),
        "no tool message is written for a normal conversation: {messages:?}"
    );
    process.shutdown().await;
}

/// 真实工具执行：工具结果原样进入下一轮请求与会话，不被丢失回填替换。
#[tokio::test]
async fn real_tool_execution_round_trips_without_lost_results() {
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
    let authority = mount_range_tool(&mut process).await;
    let script = vec![
        vec![ContentBlock::ToolUse {
            id: "call-1".into(),
            name: "range-compress".into(),
            input: serde_json::json!({
                "ranges": [{
                    "startId": "m1",
                    "endId": "m2",
                    "summary": "condensed first two"
                }]
            }),
            caller: None,
            cache_control: None,
        }],
        vec![ContentBlock::Text {
            text: "done".into(),
            citations: None,
            cache_control: None,
        }],
    ];
    mount_scripted_model(&process.root, &calls, script).await;
    mount(
        &mut process,
        codeagent_plugin_session_state::SessionStatePlugin,
        (),
    )
    .await;
    mount(&mut process, AgentRuntimePlugin, Some(authority)).await;

    run_turn(&process, &session_id, "use the tool").await;

    {
        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 2, "tool call then final reply");
        let second = labels(&calls[1].messages);
        assert!(
            second
                .iter()
                .any(|label| label == "assistant:[tool_use range-compress]"),
            "{second:?}"
        );
        assert!(
            second
                .iter()
                .any(|label| label.starts_with("user:[tool_result call-1 ")),
            "the real tool result reaches the next request: {second:?}"
        );
        assert!(
            !second
                .iter()
                .any(|label| label.contains("tool result lost")),
            "a completed tool exchange is never replaced with a lost result: {second:?}"
        );
    }

    let messages = process
        .sessions()
        .api
        .get_session_messages(&session_id, None)
        .unwrap()
        .messages;
    let results: Vec<(String, String, bool)> = messages
        .iter()
        .filter_map(|message| message.conversation())
        .flat_map(|body| body.content.iter())
        .filter_map(|block| match block {
            MessageBlock::ToolResult {
                tool_use_id,
                content,
                is_error,
            } => Some((tool_use_id.to_string(), content.to_string(), *is_error)),
            _ => None,
        })
        .collect();
    assert_eq!(results.len(), 1, "one real tool result is written");
    assert_eq!(results[0].0, "call-1");
    assert!(!results[0].2, "the real tool result is not an error");
    assert!(
        !results[0].1.contains("tool result lost"),
        "the real tool result is kept: {:?}",
        results[0]
    );
    assert!(
        messages
            .iter()
            .any(|message| message.head().id.0.starts_with("compress-")),
        "the tool actually ran and wrote its compressed summary: {messages:?}"
    );
    process.shutdown().await;
}
