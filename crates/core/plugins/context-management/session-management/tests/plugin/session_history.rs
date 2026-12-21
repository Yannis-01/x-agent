//! `session-history` / `file-backup` / `session-revert` 三个 Cordis 适配器的端到端接线测试。
//!
//! 覆盖真实运行时的服务发布顺序：transcript → session-history → file-backup（SQLite 文件历史，
//! 订阅 `PostToolUse`）→ session-revert；再经一次 `PostToolUse` 走完
//! 「建立备份 → 注册可逆变更 → 回退编排 → 恢复文件」的闭环。

use super::support;
use codeagent_plugin_session_management::ContextServiceSnapshot;
use codeagent_plugin_session_management::codeagent::event_envelope::envelope_for;
use codeagent_plugin_session_management::codeagent::file_backup::FileBackupConfig;
use codeagent_plugin_session_management::codeagent::transcript::Transcript;
use codeagent_plugin_session_management::plugin::codeagent::file_backup::FileBackupPlugin;
use codeagent_plugin_session_management::plugin::codeagent::session_history::SessionHistoryPlugin;
use codeagent_plugin_session_management::plugin::codeagent::session_revert::SessionRevertPlugin;
use context_management_contracts::session::MessageExt;
use context_management_contracts::session::service::{SessionClosedEvent, SessionDeletedEvent};
use context_management_contracts::session::session_history::{EffectRange, ReversibleEffect};
use context_management_contracts::session::session_revert::{RevertOperation, SessionRevertParams};
use context_management_contracts::session::{
    Message, MessageBlock, MessageId, SessionClosedPayload, SessionDeletedPayload,
    service::SessionHistoryService, service::SessionRevertService, service::SessionService,
};
use context_management_contracts::transcript::service::TranscriptService;
use cordis_plugin_sdk::{PreparedPlugin, Runtime};
use core_contracts::SessionId;
use hook_management_contracts::ExecuteCodeAgentHookRequest;
use hook_management_contracts::services::PostToolUseHook;
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;
use tokio::runtime::Handle;

async fn wait_until(mut condition: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !condition() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("condition becomes true before timeout");
}

#[tokio::test]
async fn closed_and_deleted_events_clear_memory_session_history() {
    let runtime = Runtime::new(Handle::current());
    let ctx = runtime.context();
    let _fiber = ctx
        .spawn(PreparedPlugin::prepare(SessionHistoryPlugin, ()).unwrap())
        .await
        .unwrap();
    let history = ctx.service_snapshot::<SessionHistoryService>().unwrap();
    let sid = SessionId::from("session-history-cleanup");
    let range = EffectRange {
        from: MessageId("m1".to_string()),
        to: None,
    };
    let effect = ReversibleEffect {
        message_id: MessageId("m1".to_string()),
        service_key: "file".to_string(),
        payload: json!({ "n": 1 }),
        recorded_at: "2026-12-01T00:00:00.000Z".to_string(),
        description: "undo file".to_string(),
    };

    history
        .api
        .record_effect(&sid, effect.message_id.clone(), effect.clone())
        .await
        .unwrap();
    assert_eq!(
        history.api.get_effects(&sid, range.clone()).unwrap().len(),
        1
    );
    ctx.emit::<SessionClosedEvent>(envelope_for::<SessionClosedEvent, _>(
        &sid,
        SessionClosedPayload {
            cwd: None,
            reason: context_management_contracts::session::SessionCloseReason::Other,
            parent_session_id: None,
            parent_type: None,
        },
    ))
    .unwrap();
    wait_until(|| {
        history
            .api
            .get_effects(&sid, range.clone())
            .unwrap()
            .is_empty()
    })
    .await;

    history
        .api
        .record_effect(&sid, effect.message_id.clone(), effect)
        .await
        .unwrap();
    assert_eq!(
        history.api.get_effects(&sid, range.clone()).unwrap().len(),
        1
    );
    ctx.emit::<SessionDeletedEvent>(envelope_for::<SessionDeletedEvent, _>(
        &sid,
        SessionDeletedPayload {
            parent_session_id: None,
            parent_type: None,
        },
    ))
    .unwrap();
    wait_until(|| {
        history
            .api
            .get_effects(&sid, range.clone())
            .unwrap()
            .is_empty()
    })
    .await;
}

#[tokio::test]
async fn post_tool_use_reaches_backup_and_revert_through_published_services() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = Runtime::new(Handle::current());
    let ctx = runtime.context();
    let mut fibers = Vec::new();
    fibers.push(
        ctx.spawn(PreparedPlugin::prepare(Transcript::new(), ()).unwrap())
            .await
            .unwrap(),
    );
    ctx.service_snapshot::<TranscriptService>()
        .unwrap()
        .api
        .register_store(Box::new(support::InMemoryBackend::new()))
        .unwrap();

    let sid = SessionId::from("session-history-plugin-wiring");
    let file = dir.path().join("note.txt");
    std::fs::write(&file, "after\n").unwrap();
    // 助手消息里带 `ToolUse` 块，file-backup 用它把编辑记录挂到 message_id/uuid 上。
    let mut edit_message = support::message(
        "m1",
        Message::Assistant,
        vec![MessageBlock::ToolUse {
            id: context_management_contracts::ToolCallId::new("tool-1".to_string()),
            name: "Edit".to_string(),
            input: json!({
                "file_path": file,
                "old_string": "before\n",
                "new_string": "after\n",
            }),
        }],
    );
    edit_message.head_mut().uuid = "uuid-m1".to_string();
    let fake = Arc::new(support::FakeSession::new());
    fake.register(&sid);
    fake.set_messages(vec![support::user_message("m0", "first"), edit_message]);
    fibers.push(
        ctx.spawn(PreparedPlugin::prepare(support::FakeSessionPlugin, fake.clone()).unwrap())
            .await
            .unwrap(),
    );
    fibers.push(
        ctx.spawn(PreparedPlugin::prepare(SessionHistoryPlugin, ()).unwrap())
            .await
            .unwrap(),
    );
    fibers.push(
        ctx.spawn(
            PreparedPlugin::prepare(
                FileBackupPlugin,
                FileBackupConfig {
                    db_path: Some(dir.path().join("file_history.db")),
                    backup_root: None,
                },
            )
            .unwrap(),
        )
        .await
        .unwrap(),
    );
    fibers.push(
        ctx.spawn(PreparedPlugin::prepare(SessionRevertPlugin, ()).unwrap())
            .await
            .unwrap(),
    );

    ctx.emit::<PostToolUseHook>(ExecuteCodeAgentHookRequest {
        invocation_id: None,
        recheck: None,
        hook_name: "PostToolUse".to_string(),
        cwd: dir.path().to_path_buf(),
        session_id: sid.as_str().to_string(),
        input: json!({
            "tool_name": "Edit",
            "tool_use_id": "tool-1",
            "tool_input": {
                "file_path": file,
                "old_string": "before\n",
                "new_string": "after\n",
            },
        }),
        managed: false,
        decision_only: false,
        budget: Duration::from_secs(5),
        non_interactive: false,
    })
    .unwrap();

    let history = ctx.service_snapshot::<SessionHistoryService>().unwrap();
    let range = EffectRange {
        from: MessageId("m1".to_string()),
        to: None,
    };
    let effects_for = |history: &Arc<SessionHistoryService>| {
        history
            .api
            .get_effects(&sid, range.clone())
            .map(|effects| effects.len())
            .unwrap_or(0)
    };
    wait_until(|| effects_for(&history) == 1).await;
    let effects = history.api.get_effects(&sid, range).unwrap();
    assert_eq!(effects[0].service_key, "file");

    // 工具之后文件又被改动，回退应把文件恢复成 PostToolUse 时的编辑前内容。
    std::fs::write(&file, "changed\n").unwrap();
    let revert = ctx.service_snapshot::<SessionRevertService>().unwrap();
    let result = revert
        .api
        .revert_session(SessionRevertParams {
            session_id: sid.clone(),
            message_id: MessageId("m1".to_string()),
            part_id: None,
            operation: Some(RevertOperation::Both),
            feedback: None,
        })
        .await
        .unwrap();

    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "before\n",
        "回退经 session-history 分发到 file-backup 恢复文件"
    );
    assert_eq!(
        result.revert.removed_message_ids,
        vec![MessageId("m1".to_string())]
    );
    assert!(result.revert.diff.is_some(), "回退报告带 diff 汇总");
    assert!(fake.messages_snapshot().len() == 1, "会话视图被截断");

    ctx.service_snapshot::<SessionService>().unwrap();
    for fiber in fibers.into_iter().rev() {
        fiber.dispose().await.unwrap();
    }
}
