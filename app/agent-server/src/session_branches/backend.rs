//! 可信分支写端口，在撤回代次时停止接纳新的事务。

use agent_contracts::{BranchCreateError, SessionBranchCommand, SessionBranchWriter};
use cordis_kernel::{
    ApplyContext, GenerationCancellation, InjectSpec, Plugin, ResourceError, Service,
};
use std::{convert::Infallible, sync::Arc};

pub(crate) struct SessionBranchService {
    writer: Arc<dyn SessionBranchWriter>,
    generation: GenerationCancellation,
}

impl Service for SessionBranchService {
    const NAME: &'static str = "codeagent.sessions.branches";
}

impl SessionBranchWriter for SessionBranchService {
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

pub(crate) struct SessionBranchPlugin;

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

    async fn apply(&self, ctx: ApplyContext, writer: &Self::Input) -> Result<(), Self::ApplyError> {
        ctx.provide(Arc::new(SessionBranchService {
            writer: writer.clone(),
            generation: ctx.cancellation(),
        }))?;
        Ok(())
    }
}
