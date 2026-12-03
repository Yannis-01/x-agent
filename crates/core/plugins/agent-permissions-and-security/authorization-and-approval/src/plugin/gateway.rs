pub use authorization_and_approval_contracts::services::PolicyService;
use authorization_and_approval_contracts::services::{
    GatewayAccess, GatewayGuard, GatewaySource, GatewaySourceId, PolicyBackend,
};
use core_contracts::capability::*;
use std::collections::BTreeSet;
// 可信 Policy 的 Cordis generation 与共享审批状态。

use crate::gateway::CapabilityGateway;
use authorization_and_approval_contracts::services::PolicyRules;
use cordis_plugin_sdk::{GenerationCancellation, InjectSpec, Plugin, PluginRunContext, Service};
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
pub use worker::validate_worker_call_identity;

struct ManagedPolicy {
    gateway: Arc<Mutex<CapabilityGateway>>,
    active: AtomicBool,
    generation: GenerationCancellation,
    rules: Option<Arc<PolicyRules>>,
}

impl ManagedPolicy {
    fn try_install_and_publish(self: &Arc<Self>, context: &PluginRunContext) -> io::Result<bool> {
        let mut gateway = match self.gateway.try_lock() {
            Ok(gateway) => gateway,
            Err(std::sync::TryLockError::WouldBlock) => return Ok(false),
            Err(std::sync::TryLockError::Poisoned(_)) => {
                return Err(io::Error::other("policy gateway is poisoned"));
            }
        };
        if !self.is_active() {
            return Err(io::Error::other(
                "trusted policy rules generation is closed",
            ));
        }
        // Consumers cannot use a successful publication until this mutex releases.
        rules::publish(&mut gateway, self.rules.as_deref(), || {
            context
                .provide(Arc::new(PolicyService::new(ManagedBackend(self.clone()))))
                .map(|_| ())
                .map_err(io::Error::other)
        })?;
        Ok(true)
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
pub struct PolicyPlugin {
    require_rules: bool,
}

impl PolicyPlugin {
    pub fn requiring_rules() -> Self {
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
        context: PluginRunContext,
        gateway: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let rules = if self.require_rules {
            Some(
                context
                    .service_snapshot::<PolicyRules>()
                    .map_err(io::Error::other)?,
            )
        } else {
            None
        };
        let service = Arc::new(ManagedPolicy {
            gateway: gateway.clone(),
            active: AtomicBool::new(true),
            generation: context.cancellation(),
            rules,
        });
        let retired = service.clone();
        let _retirement = context
            .defer("effect", move || retired.close())
            .map_err(io::Error::other)?;
        loop {
            // The final apply poll publishes and commits without yielding. A
            // blocking waiter only waits for availability; it never mutates state.
            if service.try_install_and_publish(&context)? {
                return Ok(());
            }
            let waiting = service.gateway.clone();
            tokio::task::spawn_blocking(move || {
                let _guard = waiting
                    .lock()
                    .map_err(|_| io::Error::other("policy gateway is poisoned"))?;
                Ok::<_, io::Error>(())
            })
            .await
            .map_err(io::Error::other)??;
        }
    }
}

struct ManagedBackend(Arc<ManagedPolicy>);
impl PolicyBackend for ManagedBackend {
    fn gateway_source(&self) -> Option<GatewaySourceId> {
        self.0.gateway.gateway_source()
    }
    fn lock(&self) -> Option<GatewayGuard<'_>> {
        self.0.lock().map(guard_gateway)
    }
    fn is_active(&self) -> bool {
        self.0.is_active()
    }
    fn authorize_verified_read_only_worker(
        &self,
        identity: &core_contracts::TextProviderIdentity,
        context: &core_contracts::CallContext,
    ) -> Result<(), core_contracts::ErrorCategory> {
        self.0
            .authorize_verified_read_only_worker(identity, context)
    }
}
pub fn guard_gateway(guard: MutexGuard<'_, CapabilityGateway>) -> GatewayGuard<'_> {
    GatewayGuard::new(ManagedGuard(guard))
}
struct ManagedGuard<'a>(MutexGuard<'a, CapabilityGateway>);
impl GatewayAccess for ManagedGuard<'_> {
    fn restrict_capability(&mut self, capability: &str, restriction: CapabilityRestriction) {
        self.0.restrict_capability(capability, restriction)
    }
    fn allows_approved_capability(
        &self,
        plugin_id: &str,
        capability: &str,
        permissions: &BTreeSet<String>,
    ) -> bool {
        self.0
            .allows_approved_capability(plugin_id, capability, permissions)
    }
    fn allows_permissions(&self, plugin_id: &str, permissions: &BTreeSet<String>) -> bool {
        self.0.allows_permissions(plugin_id, permissions)
    }
    fn register_permissions(&mut self, plugin_id: String, permissions: BTreeSet<String>) {
        self.0.register_permissions(plugin_id, permissions)
    }
    fn evaluate(&mut self, request: &CapabilityRequest) -> Result<PolicyDecision, GatewayError> {
        self.0.evaluate(request)
    }
    fn evaluate_with_approval_id(
        &mut self,
        request: &CapabilityRequest,
        approval_id: String,
    ) -> Result<PolicyDecision, GatewayError> {
        self.0.evaluate_with_approval_id(request, approval_id)
    }
    fn discard_pending_approval(&mut self, approval_id: &str) {
        self.0.discard_pending_approval(approval_id)
    }
    fn respond(
        &mut self,
        approval_id: &str,
        request: &CapabilityRequest,
        response: ApprovalResponse,
    ) -> Result<(), GatewayError> {
        self.0.respond(approval_id, request, response)
    }
    fn authorize(
        &mut self,
        approval_id: &str,
        request: &CapabilityRequest,
    ) -> Result<PolicyDecision, GatewayError> {
        self.0.authorize(approval_id, request)
    }
}
