//! `instance.dispose` 的会话侧订阅者：按目标列出会话并中止活动 Run。
//!
//! 只恢复旧 CodeAgent 的能力：不关闭会话、不删除转录，也不调用
//! `AgentRuntimeApi::dispose` 销毁运行时实例；真正的实例销毁留待后续按需启用。
//! 旧实现清理的“回复等待项”在 Core 中没有对应的注册表，这里不再清理。

use agent_runtime_contracts::runtime::AbortDisposition;
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::session::ListSessionsParams;
use cordis_plugin_sdk::{Listener, PluginRunContext};
use core_runtime_services::server_lifecycle::{
    InstanceDisposePartResult, InstanceDisposeRequested,
};
use std::{io, sync::Arc};

/// 注册实例处置监听；监听句柄由插件代次持有，退役时随上下文撤销。
pub(crate) fn mount(ctx: &PluginRunContext) -> io::Result<()> {
    let sessions = ctx
        .service_snapshot::<SessionService>()
        .map_err(io::Error::other)?;
    let runtime = ctx
        .service_snapshot::<AgentRuntimeService>()
        .map_err(io::Error::other)?;
    ctx.on(Listener::<InstanceDisposeRequested>::responder(
        move |_, request| {
            let sessions = Arc::clone(&sessions);
            let runtime = Arc::clone(&runtime);
            async move { Ok(Some(dispose(&sessions, &runtime, &request).await)) }
        },
    ))
    .map_err(io::Error::other)?;
    Ok(())
}

async fn dispose(
    sessions: &SessionService,
    runtime: &AgentRuntimeService,
    request: &InstanceDisposeRequested,
) -> InstanceDisposePartResult {
    // 旧实现以 workspace 优先定位目标；带 workspace 时只按工作区列会话。
    let params = ListSessionsParams {
        workspace_id: request.workspace.clone().map(Into::into),
        directory: if request.workspace.is_some() {
            None
        } else {
            request.directory.clone()
        },
        ..Default::default()
    };
    let mut result = InstanceDisposePartResult::default();
    let targets = match sessions.api.list_sessions(params).await {
        Ok(targets) => targets,
        Err(error) => {
            result
                .errors
                .push(format!("list sessions failed: {error:?}"));
            return result;
        }
    };
    for session in targets {
        let session_id = session.info.id;
        match runtime.api.abort(&session_id).await {
            Ok(receipt) => match receipt.disposition {
                AbortDisposition::Accepted | AbortDisposition::AlreadyInterrupting => {
                    result.aborted_sessions = result.aborted_sessions.saturating_add(1);
                }
                // 已停止或实例已轮换都视为目标不再活动，不计失败。
                AbortDisposition::NotRunning | AbortDisposition::StaleRun => {}
            },
            Err(error) => result.errors.push(format!("abort {session_id}: {error}")),
        }
    }
    result
}
