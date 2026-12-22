//! 订阅会话事件，自动维护 Workspace 与会话的关联。
//!
//! - `session-management/session/created`：按创建时的工作目录建立关联。
//! - `session-management/session/cwd_change`：仅在真实会话目录切换（`SessionDirectory`）时按切换后
//!   的工作目录换绑关联；Worktree 的运行时目录切换（`RuntimeDirectory`）不改变会话归属。
//! - `session-management/session/next/deleted`：会话永久删除后移除关联。
//!
//! 会话恢复不改变关联，因此不订阅恢复事件；缺失或过期的关联由启动对账修复。
//!
//! 监听随插件代次登记和撤销。处理失败只记录日志：会话本身不受影响，缺失的关联由下一次
//! 启动对账补齐。

use crate::workspace::WorkspaceState;
use context_management_contracts::session::service::session_meta_cwd::events::SessionCwdChangeEvent;
use context_management_contracts::session::service::{SessionCreatedEvent, SessionDeletedEvent};
use context_management_contracts::session::session::{
    SessionCreatedPayload, SessionDeletedPayload,
};
use context_management_contracts::session::session_meta_cwd::{
    CwdChangeKind, SessionCwdChangePayload,
};
use context_management_contracts::{EventEnvelope, SessionEventEnvelope};
use cordis_plugin_sdk::{Listener, ListenerOptions, PluginRunContext};
use std::{io, sync::Arc};

use crate::LOG_TARGET;

/// 为当前代次登记两个会话事件监听。
pub(super) fn mount(ctx: &PluginRunContext, state: Arc<WorkspaceState>) -> io::Result<()> {
    let created = state.clone();
    ctx.on(Listener::<SessionCreatedEvent>::new(
        move |_ctx, envelope: EventEnvelope<SessionCreatedPayload>| {
            let state = created.clone();
            let session_id = envelope.session_id();
            let cwd = envelope.properties.cwd;
            async move {
                record(
                    state.attach(&session_id, &cwd).await,
                    "session_association_failed",
                );
                Ok(())
            }
        },
    )
    .options(ListenerOptions::global()))
        .map_err(io::Error::other)?;
    let moved = state.clone();
    ctx.on(Listener::<SessionCwdChangeEvent>::new(
        move |_ctx, envelope: EventEnvelope<SessionCwdChangePayload>| {
            let state = moved.clone();
            let session_id = envelope.session_id();
            let kind = envelope.properties.kind;
            let directory = envelope.properties.directory;
            async move {
                if kind != CwdChangeKind::SessionDirectory {
                    return Ok(());
                }
                record(
                    state.attach(&session_id, &directory).await,
                    "session_cwd_change_association_failed",
                );
                Ok(())
            }
        },
    )
    .options(ListenerOptions::global()))
        .map_err(io::Error::other)?;

    let deleted = state;
    ctx.on(Listener::<SessionDeletedEvent>::new(
        move |_ctx, envelope: EventEnvelope<SessionDeletedPayload>| {
            let state = deleted.clone();
            let session_id = envelope.session_id();
            async move {
                record(
                    state.detach(&session_id).await,
                    "session_dissociation_failed",
                );
                Ok(())
            }
        },
    )
    .options(ListenerOptions::global()))
        .map_err(io::Error::other)?;
    Ok(())
}

fn record(result: Result<(), crate::workspace::WorkspaceError>, event: &'static str) {
    if let Err(error) = result
        && error != crate::workspace::WorkspaceError::Unavailable
    {
        agent_telemetry::event!(Warn, "workspace_session_event_failed");
        tracing::warn!(
            target: LOG_TARGET,
            error_type = crate::error_type(&error),
            event_name = event,
            "workspace_session_event_failed"
        );
    }
}
