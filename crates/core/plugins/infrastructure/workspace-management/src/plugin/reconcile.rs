//! 启动对账：补齐缺失的关联，清理会话已不存在的关联。
//!
//! 对账在后台任务中执行：先按会话清单补建关联，再逐条核对已登记的关联。插件退役时任务
//! 随代次取消，已完成的步骤保持有效。

use crate::workspace::{SessionDirectory, SessionDirectorySource, WorkspaceError, WorkspaceState};
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{ListSessionsParams, SessionError, SessionScope};
use context_management_contracts::{BoxFuture, SessionId};
use cordis_plugin_sdk::ServiceRef;
use std::sync::Arc;

use crate::LOG_TARGET;

/// 用会话服务提供对账所需的会话目录。
pub(crate) struct SessionServiceDirectory {
    sessions: ServiceRef<SessionService>,
}

impl SessionServiceDirectory {
    pub(crate) fn new(sessions: ServiceRef<SessionService>) -> Self {
        Self { sessions }
    }
}

impl SessionDirectorySource for SessionServiceDirectory {
    fn list_sessions(&self) -> BoxFuture<'_, Result<Vec<SessionDirectory>, WorkspaceError>> {
        Box::pin(async move {
            let responses = self
                .sessions
                .call_async(|sessions, _| async move {
                    sessions
                        .api
                        .list_sessions(ListSessionsParams {
                            scope: Some(SessionScope::All),
                            ..ListSessionsParams::default()
                        })
                        .await
                })
                .await
                .map_err(|_| WorkspaceError::Unavailable)?
                .map_err(|_| WorkspaceError::Unavailable)?;
            Ok(responses
                .into_iter()
                .map(|response| SessionDirectory {
                    session_id: response.info.id,
                    cwd: response.info.directory,
                })
                .collect())
        })
    }

    fn session_exists(&self, session_id: SessionId) -> BoxFuture<'_, Result<bool, WorkspaceError>> {
        Box::pin(async move {
            match self
                .sessions
                .call_async(move |sessions, _| async move {
                    sessions.api.get_session(&session_id).await
                })
                .await
            {
                Ok(Ok(_)) => Ok(true),
                // 注册表、转录初始记录与转录摘要三处都查不到才是已删除。
                Ok(Err(SessionError::NotFound)) => Ok(false),
                _ => Err(WorkspaceError::Unavailable),
            }
        })
    }
}

/// 执行一次对账；任一步无法完成时结束本次对账并记录日志。
pub(crate) async fn run(state: Arc<WorkspaceState>, source: Arc<dyn SessionDirectorySource>) {
    let mut attached = 0usize;
    let mut detached = 0usize;
    let result: Result<(), WorkspaceError> = async {
        let sessions = source.list_sessions().await?;
        attached = sessions.len();
        for SessionDirectory { session_id, cwd } in sessions {
            if state.cancellation.is_cancelled() {
                return Ok(());
            }
            state.attach(&session_id, &cwd).await?;
        }
        for (workspace_id, session_id) in state.repository.list_associations().await? {
            if state.cancellation.is_cancelled() {
                return Ok(());
            }
            if !source
                .session_exists(SessionId::from(session_id.clone()))
                .await?
            {
                state
                    .repository
                    .detach(&workspace_id, &session_id, &crate::clock::now())
                    .await?;
                detached += 1;
            }
        }
        Ok(())
    }
    .await;
    if let Err(error) = result {
        agent_telemetry::event!(Warn, "workspace_reconciliation_stopped");
        tracing::warn!(
            target: LOG_TARGET,
            error_type = crate::error_type(&error),
            attached,
            detached,
            "workspace_reconciliation_stopped"
        );
    } else {
        // 对账是后台维护任务，正常完成只记 DEBUG。
        agent_telemetry::event!(Debug, "workspace_reconciliation_completed");
        tracing::debug!(
            target: LOG_TARGET,
            attached,
            detached,
            "workspace_reconciliation_completed"
        );
    }
}
