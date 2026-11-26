//! 最终授权服务及独占操作端口。具体权限、审批记录和规则收紧由网关插件持有。
use agent_contracts::{CallContext, ErrorCategory, TextProviderIdentity, capability::*};
use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex},
};
#[derive(Clone, Debug)]
pub struct GatewaySourceId(Arc<dyn std::any::Any + Send + Sync>);
impl GatewaySourceId {
    pub fn same_source(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
pub trait GatewaySource {
    fn gateway_source(&self) -> Option<GatewaySourceId>;
}
impl<T: Send + 'static> GatewaySource for Arc<Mutex<T>> {
    fn gateway_source(&self) -> Option<GatewaySourceId> {
        Some(GatewaySourceId(self.clone()))
    }
}
pub trait GatewayAccess {
    fn restrict_capability(&mut self, capability: &str, restriction: CapabilityRestriction);
    fn allows_approved_capability(
        &self,
        plugin_id: &str,
        capability: &str,
        permissions: &BTreeSet<String>,
    ) -> bool;
    fn allows_permissions(&self, plugin_id: &str, permissions: &BTreeSet<String>) -> bool;
    fn register_permissions(&mut self, plugin_id: String, permissions: BTreeSet<String>);
    fn evaluate(&mut self, request: &CapabilityRequest) -> Result<PolicyDecision, GatewayError>;
    fn evaluate_with_approval_id(
        &mut self,
        request: &CapabilityRequest,
        approval_id: String,
    ) -> Result<PolicyDecision, GatewayError>;
    fn discard_pending_approval(&mut self, approval_id: &str);
    fn respond(
        &mut self,
        approval_id: &str,
        request: &CapabilityRequest,
        response: ApprovalResponse,
    ) -> Result<(), GatewayError>;
    fn authorize(
        &mut self,
        approval_id: &str,
        request: &CapabilityRequest,
    ) -> Result<PolicyDecision, GatewayError>;
}
pub struct GatewayGuard<'a>(Box<dyn GatewayAccess + 'a>);
impl<'a> GatewayGuard<'a> {
    pub fn new(guard: impl GatewayAccess + 'a) -> Self {
        Self(Box::new(guard))
    }
    pub fn restrict_capability(&mut self, capability: &str, restriction: CapabilityRestriction) {
        self.0.restrict_capability(capability, restriction)
    }
    pub fn allows_approved_capability(
        &self,
        plugin_id: &str,
        capability: &str,
        permissions: &BTreeSet<String>,
    ) -> bool {
        self.0
            .allows_approved_capability(plugin_id, capability, permissions)
    }
    pub fn allows_permissions(&self, plugin_id: &str, permissions: &BTreeSet<String>) -> bool {
        self.0.allows_permissions(plugin_id, permissions)
    }
    pub fn register_permissions(
        &mut self,
        plugin_id: impl Into<String>,
        permissions: impl IntoIterator<Item = String>,
    ) {
        self.0
            .register_permissions(plugin_id.into(), permissions.into_iter().collect())
    }
    pub fn evaluate(
        &mut self,
        request: &CapabilityRequest,
    ) -> Result<PolicyDecision, GatewayError> {
        self.0.evaluate(request)
    }
    pub fn evaluate_with_approval_id(
        &mut self,
        request: &CapabilityRequest,
        approval_id: String,
    ) -> Result<PolicyDecision, GatewayError> {
        self.0.evaluate_with_approval_id(request, approval_id)
    }
    pub fn discard_pending_approval(&mut self, approval_id: &str) {
        self.0.discard_pending_approval(approval_id)
    }
    pub fn respond(
        &mut self,
        approval_id: &str,
        request: &CapabilityRequest,
        response: ApprovalResponse,
    ) -> Result<(), GatewayError> {
        self.0.respond(approval_id, request, response)
    }
    pub fn authorize(
        &mut self,
        approval_id: &str,
        request: &CapabilityRequest,
    ) -> Result<PolicyDecision, GatewayError> {
        self.0.authorize(approval_id, request)
    }
}
pub trait PolicyBackend: Send + Sync + 'static {
    fn gateway_source(&self) -> Option<GatewaySourceId>;
    fn lock(&self) -> Option<GatewayGuard<'_>>;
    fn is_active(&self) -> bool;
    fn authorize_verified_read_only_worker(
        &self,
        identity: &TextProviderIdentity,
        context: &CallContext,
    ) -> Result<(), ErrorCategory>;
}
pub struct PolicyService(Arc<dyn PolicyBackend>);
impl PolicyService {
    pub fn new(backend: impl PolicyBackend) -> Self {
        Self(Arc::new(backend))
    }
    pub fn gateway_source(&self) -> Option<GatewaySourceId> {
        self.0.gateway_source()
    }
    pub fn owns_gateway(&self, gateway: &impl GatewaySource) -> bool {
        self.0
            .gateway_source()
            .zip(gateway.gateway_source())
            .is_some_and(|(a, b)| a.same_source(&b))
    }
    pub fn lock(&self) -> Option<GatewayGuard<'_>> {
        self.0.lock()
    }
    pub fn is_active(&self) -> bool {
        self.0.is_active()
    }
    pub fn authorize_verified_read_only_worker(
        &self,
        identity: &TextProviderIdentity,
        context: &CallContext,
    ) -> Result<(), ErrorCategory> {
        self.0
            .authorize_verified_read_only_worker(identity, context)
    }
}
impl cordis_kernel::Service for PolicyService {
    const NAME: &'static str = "codeagent.policy";
}
pub trait KernelPrerequisite: Send + Sync + 'static {
    fn is_active(&self) -> bool {
        true
    }
}
impl KernelPrerequisite for PolicyService {
    fn is_active(&self) -> bool {
        self.is_active()
    }
}

impl GatewayAccess for GatewayGuard<'_> {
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
