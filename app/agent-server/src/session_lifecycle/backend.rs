//! 只把归档与恢复委托给已选的可信代次。

use agent_contracts::{
    SessionCommand, SessionLifecycleError, SessionLifecycleStore, SessionTransition,
};
use agent_storage_sqlite::SqliteStore;
use cordis_kernel::{
    ApplyContext, GenerationCancellation, InjectSpec, Plugin, ResourceError, Service,
};
use std::{convert::Infallible, sync::Arc};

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

pub(crate) struct SessionLifecycleService {
    writer: Arc<dyn SessionLifecycleStore>,
    cancellation: GenerationCancellation,
}

impl Service for SessionLifecycleService {
    const NAME: &'static str = "codeagent.sessions.lifecycle";
}

impl SessionLifecycleService {
    fn change(
        &self,
        command: SessionCommand<'_>,
    ) -> Result<SessionTransition, SessionLifecycleError> {
        if self.cancellation.is_cancelled() {
            return Err(SessionLifecycleError::Unavailable);
        }
        // 已接纳的同步事务自行提交或回滚，代次退役后拒绝新命令。
        self.writer.change(command)
    }
}

pub(crate) struct SessionLifecyclePlugin;

impl Plugin for SessionLifecyclePlugin {
    type Config = Arc<dyn SessionLifecycleStore>;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        SessionLifecycleService::NAME
    }

    fn prepare(&self, writer: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(writer)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, ctx: ApplyContext, writer: &Self::Input) -> Result<(), ResourceError> {
        ctx.provide(Arc::new(SessionLifecycleService {
            writer: writer.clone(),
            cancellation: ctx.cancellation(),
        }))?;
        Ok(())
    }
}
