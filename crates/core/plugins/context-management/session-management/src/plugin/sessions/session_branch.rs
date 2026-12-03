use context_management_contracts::{BranchCreateError, SessionBranchCommand, SessionBranchWriter};

use context_management_contracts::services::SessionBranchService;

use cordis_plugin_sdk::{
    GenerationCancellation, InjectSpec, Plugin, PluginRunContext, ResourceError, Service,
};

use std::{convert::Infallible, sync::Arc};

struct ManagedSessionBranch {
    writer: Arc<dyn SessionBranchWriter>,
    generation: GenerationCancellation,
}

impl SessionBranchWriter for ManagedSessionBranch {
    fn create_checked_branch(
        &self,
        command: SessionBranchCommand<'_>,
    ) -> Result<(), BranchCreateError> {
        if self.generation.is_cancelled() {
            return Err(BranchCreateError::Unavailable);
        }
        // 已进入事务的命令仍返回真实提交结果，允许客户端确认原回执。
        self.writer.create_checked_branch(command)
    }
}

pub struct SessionBranchPlugin;

impl Plugin for SessionBranchPlugin {
    type Config = Arc<dyn SessionBranchWriter>;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        SessionBranchService::NAME
    }

    fn prepare(&self, writer: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(writer)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        writer: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        ctx.provide(Arc::new(SessionBranchService::new(Arc::new(
            ManagedSessionBranch {
                writer: writer.clone(),
                generation: ctx.cancellation(),
            },
        ))))?;
        Ok(())
    }
}
