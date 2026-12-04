pub(crate) use codeagent_plugin_session_management::sessions::SessionLifecyclePlugin;
pub(crate) use context_management_contracts::services::SessionLifecycleService;
// 只把归档与恢复委托给已选的可信代次。

use codeagent_plugin_session_management::storage::SqliteStore;
use core_contracts::{
    SessionCommand, SessionLifecycleError, SessionLifecycleStore, SessionTransition,
};

use std::sync::Arc;

pub(crate) enum Backend {
    Managed(Arc<SessionLifecycleService>),
    Standalone(SqliteStore),
}

impl Backend {
    pub(super) fn change(
        self,
        command: SessionCommand<'_>,
    ) -> Result<SessionTransition, SessionLifecycleError> {
        match self {
            Self::Managed(service) => service.change(command),
            Self::Standalone(store) => {
                let transition = store.change(command)?;
                // 独立宿主保留提交后尝试快照的行为。生产使用存储通知和原生快照服务。
                if let Some(now) = &transition.committed_at
                    && let Err(error) = crate::persistence::snapshot_for(
                        &store,
                        command.session_id,
                        &format!(
                            "session-state:{}:{}",
                            command.session_id, transition.state_version
                        ),
                        now,
                    )
                {
                    tracing::warn!(%error, "threshold snapshot capture failed after session transition");
                }
                Ok(transition)
            }
        }
    }
}
