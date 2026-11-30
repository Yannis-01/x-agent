//! 将独立的执行内核发布为 Cordis Service，按实际装配的依赖代次接纳执行。

mod text;
pub use text::{TextKernelPlugin, TextKernelService};

use crate::codeagent_plugin_agent_runtime::agent_loop::{
    Kernel, KernelModelProvider, KernelTextGateway,
};
use cordis_plugin_sdk::{GenerationCancellation, InjectSpec, Plugin, PluginRunContext, Service};
use std::{
    any::Any,
    convert::Infallible,
    io,
    marker::PhantomData,
    sync::{Arc, Weak},
};

/// 由生产部署的可信服务实现，用于代次进入退休阶段时立即停止新接纳。
pub use core_services::base::KernelPrerequisite;

/// 所选内核代次或其必需依赖已停止接纳。
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
#[error("agent kernel is unavailable")]
pub struct KernelUnavailable;

/// 接纳本轮执行端口的入口。执行循环继续由最小 Kernel 实现。
pub struct KernelService {
    generation: GenerationCancellation,
    policy: Weak<dyn KernelPrerequisite>,
    storage: Weak<dyn Any + Send + Sync>,
}

impl Service for KernelService {
    const NAME: &'static str = "codeagent.kernel";
}

impl KernelService {
    /// 本轮端口由应用装配选定，不在执行循环中重新查询运行时或刷新版本。
    pub fn kernel<'a, P: KernelModelProvider, G: KernelTextGateway>(
        &self,
        provider: &'a P,
        gateway: &'a G,
    ) -> Result<Kernel<'a, P, G>, KernelUnavailable> {
        if !self.is_available() {
            return Err(KernelUnavailable);
        }

        Ok(Kernel::new(provider, gateway))
    }

    /// 过期的 Service 句柄不得复用新代次的授权或存储实例。
    pub fn is_available(&self) -> bool {
        !self.generation.is_cancelled()
            && self
                .policy
                .upgrade()
                .is_some_and(|policy| policy.is_active())
            && self.storage.upgrade().is_some()
    }
}

/// 按具体授权和持久化服务声明必需依赖。内核不持有应用或存储实现。
pub struct KernelPlugin<P, S> {
    dependencies: PhantomData<fn() -> (P, S)>,
}

impl<P, S> KernelPlugin<P, S> {
    pub const fn new() -> Self {
        Self {
            dependencies: PhantomData,
        }
    }
}

impl<P, S> Default for KernelPlugin<P, S> {
    fn default() -> Self {
        Self::new()
    }
}

impl<P, S> Plugin for KernelPlugin<P, S>
where
    P: Service + KernelPrerequisite,
    S: Service,
{
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        KernelService::NAME
    }

    fn prepare(&self, (): ()) -> Result<(), Infallible> {
        Ok(())
    }

    fn inject(&self, (): &()) -> InjectSpec {
        InjectSpec::none().require::<P>().require::<S>()
    }

    async fn apply(&self, context: PluginRunContext, (): &()) -> Result<(), io::Error> {
        let policy = context.service_snapshot::<P>().map_err(io::Error::other)?;
        let persistence = context.service_snapshot::<S>().map_err(io::Error::other)?;
        let policy: Arc<dyn KernelPrerequisite> = policy;
        let storage: Arc<dyn Any + Send + Sync> = persistence;
        let service = KernelService {
            generation: context.cancellation(),
            policy: Arc::downgrade(&policy),
            storage: Arc::downgrade(&storage),
        };
        context
            .provide(Arc::new(service))
            .map_err(io::Error::other)?;
        Ok(())
    }
}
