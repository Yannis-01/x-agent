//! 可信 Policy 的 Cordis generation 与共享审批状态。

use agent_capability_gateway::CapabilityGateway;
use agent_plugins_policy::PolicyRules;
use cordis_kernel::{ApplyContext, GenerationCancellation, InjectSpec, Plugin, Service};
use std::{
    convert::Infallible,
    io,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
};

mod rules;
mod worker;
pub(crate) use worker::validate_worker_call_identity;

pub(crate) struct PolicyService {
    gateway: Arc<Mutex<CapabilityGateway>>,
    active: AtomicBool,
    generation: GenerationCancellation,
    rules: Option<Arc<PolicyRules>>,
}

impl Service for PolicyService {
    const NAME: &'static str = "codeagent.policy";
}

impl PolicyService {
    pub(crate) fn owns_gateway(&self, gateway: &Arc<Mutex<CapabilityGateway>>) -> bool {
        Arc::ptr_eq(&self.gateway, gateway)
    }

    pub(crate) fn lock(&self) -> Option<MutexGuard<'_, CapabilityGateway>> {
        if !self.is_active() {
            return None;
        }
        let gateway = self.gateway.lock().ok()?;
        // 等锁期间可能已开始卸载，不能使用过期授权。
        self.is_active().then_some(gateway)
    }

    pub(crate) fn is_active(&self) -> bool {
        !self.generation.is_cancelled()
            && self.active.load(Ordering::Acquire)
            && self.rules.as_ref().is_none_or(|rules| rules.is_active())
            && !self.gateway.is_poisoned()
    }

    async fn close(self: Arc<Self>) -> Result<(), tokio::task::JoinError> {
        // 立即停止接纳，实际等锁由阻塞池完成，Cordis 的其他清理任务可以继续。
        self.active.store(false, Ordering::Release);
        tokio::task::spawn_blocking(move || {
            let _exclusive = self
                .gateway
                .lock()
                .unwrap_or_else(|error| error.into_inner());
        })
        .await
    }
}

#[derive(Default)]
pub(crate) struct PolicyPlugin {
    require_rules: bool,
}

impl PolicyPlugin {
    pub(super) fn requiring_rules() -> Self {
        Self {
            require_rules: true,
        }
    }
}

impl Plugin for PolicyPlugin {
    type Config = Arc<Mutex<CapabilityGateway>>;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        PolicyService::NAME
    }

    fn prepare(&self, gateway: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(gateway)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        let spec = InjectSpec::none();
        if self.require_rules {
            spec.require::<PolicyRules>()
        } else {
            spec
        }
    }

    async fn apply(
        &self,
        context: ApplyContext,
        gateway: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let rules = if self.require_rules {
            let rules = context
                .try_service::<PolicyRules>()
                .map_err(io::Error::other)?;
            let mut gateway = gateway
                .lock()
                .map_err(|_| io::Error::other("policy gateway is poisoned"))?;
            if !rules.is_active() {
                return Err(io::Error::other(
                    "trusted policy rules generation is closed",
                ));
            }
            rules::tighten(&mut gateway, &rules);
            Some(rules)
        } else {
            None
        };
        let service = Arc::new(PolicyService {
            gateway: gateway.clone(),
            active: AtomicBool::new(true),
            generation: context.cancellation(),
            rules,
        });
        let retired = service.clone();
        let _retirement = context
            .effect(move || retired.close())
            .map_err(io::Error::other)?;
        let _publication = context.provide(service).map_err(io::Error::other)?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "../../tests/unit/service/critical_policy/tests.rs"]
mod tests;
