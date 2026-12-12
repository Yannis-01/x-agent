//! v1 副作用（产物与账本）适配的 mock。
//!
//! 派发与证据核对仍按契约执行，产物网关本身退化为“无后端”：任何产物调用都被拒绝，
//! 也不创建文件。

use codeagent_plugin_session_management::storage::SqliteStore;
use context_management_contracts::services::EffectLedgerService;
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, ResourceError};
use std::{collections::BTreeSet, convert::Infallible, fs::File, sync::Arc};
use tool_execution_contracts::services::{ArtifactFiles, ArtifactGateway};

pub mod artifact {
    //! 产物工具的身份、摘要与证据。

    use agent_runtime_contracts::ExternalInvocationKind;
    use core_contracts::RecoveryIssue;
    use std::io;
    use tool_execution_contracts::artifact::{
        ConfirmedReference, EffectDescriptor, EffectEvidence, EffectKey,
    };
    use tool_execution_contracts::services::ArtifactFiles;

    pub const PLUGIN_ID: &str = "codeagent.tool.artifact";
    pub const PLUGIN_VERSION: &str = env!("CARGO_PKG_VERSION");
    pub const PERMISSION: &str = "artifact:write";
    pub const POLICY_VERSION: &str = "v1";

    pub fn hash(bytes: &[u8]) -> String {
        use sha2::Digest;
        format!("{:x}", sha2::Sha256::digest(bytes))
    }

    /// mock 版本的产物证据：只看目录中是否已有对应摘要。
    pub struct FileEvidence(pub ArtifactFiles);

    pub fn artifact_evidence(files: ArtifactFiles) -> FileEvidence {
        FileEvidence(files)
    }

    fn descriptor() -> EffectDescriptor<'static> {
        EffectDescriptor {
            kind: ExternalInvocationKind::Tool,
            plugin_id: PLUGIN_ID,
            plugin_version: PLUGIN_VERSION,
            capability: "artifact",
            action: "save",
            required_permissions: &[PERMISSION],
            policy_version: POLICY_VERSION,
            package_digest: None,
        }
    }

    impl EffectEvidence for FileEvidence {
        fn descriptor(&self) -> EffectDescriptor<'_> {
            descriptor()
        }

        fn verify_effect(&self, key: EffectKey<'_>) -> io::Result<Option<ConfirmedReference>> {
            if !self.0.matches(key.invocation_id, key.request_digest)? {
                return Ok(None);
            }
            Ok(ConfirmedReference::new(format!(
                "artifact:{}:{}",
                key.invocation_id, key.request_digest
            )))
        }
    }

    /// 未使用的占位，保持模块与 v1 相同的导入面。
    #[allow(dead_code)]
    fn _unused(_: RecoveryIssue) {}
}

pub mod dispatch {
    //! 受批准副作用的派发与证据核对。

    use super::artifact::hash;
    use agent_runtime_contracts::{
        EffectLedgerError, EffectReplay, ExternalInvocationIntent, InvocationAdmission,
    };
    use authorization_and_approval_contracts::ApprovalBindingRecord;
    use core_contracts::capability::{CapabilityRequest, RiskLevel};
    use core_contracts::{ApprovalCapability, ApprovalRisk};
    use core_contracts::{CallContext, ErrorCategory};
    use std::time::UNIX_EPOCH;
    pub use tool_execution_contracts::artifact::*;
    use tool_execution_contracts::services::EffectEnvironment;

    pub fn dispatch<D: EffectEvidence>(
        state: &impl EffectEnvironment,
        attempt: ApprovedEffect<'_>,
        driver: &D,
        publish: impl FnOnce(EffectKey<'_>) -> Result<(), PublicationFailure>,
    ) -> Result<DispatchOutcome, ErrorCategory> {
        let ledger = state.effect_ledger().ok_or(ErrorCategory::Unavailable)?;
        check_active(attempt.context)?;
        let request = capability_request(attempt.capability, attempt.context)?;
        let descriptor = driver.descriptor();
        let target = descriptor.target();
        if request.plugin_id != descriptor.plugin_id
            || request.plugin_version != descriptor.plugin_version
            || request.capability != descriptor.capability
            || request.action != descriptor.action
            || request.policy_version != descriptor.policy_version
            || !descriptor
                .required_permissions
                .iter()
                .all(|permission| request.permissions.contains(*permission))
        {
            return Ok(DispatchOutcome::Denied);
        }
        let digest = core_contracts::capability::binding_digest(&request);
        let binding = ApprovalBindingRecord {
            approval_id: attempt.approval.as_str(),
            turn_id: &request.turn_id,
            session_id: &request.session_id,
            subject_id: &request.subject_id,
            binding_digest: &digest,
        };
        let identity = hash(attempt.approval.as_str().as_bytes());
        let key = EffectKey {
            invocation_id: &identity,
            request_digest: &request.parameter_digest,
        };
        let budget = serde_json::to_string(&attempt.budget).map_err(|_| ErrorCategory::Internal)?;
        let intent = ExternalInvocationIntent {
            invocation_id: key.invocation_id,
            turn_id: &request.turn_id,
            session_id: &request.session_id,
            turn_state_version: attempt.turn_version,
            kind: descriptor.kind,
            plugin_id: descriptor.plugin_id,
            plugin_version: descriptor.plugin_version,
            idempotency_key: attempt.approval.as_str(),
            request_digest: key.request_digest,
            budget_snapshot_json: &budget,
        };
        let admission = {
            let policy = state.lock_policy().ok_or(ErrorCategory::Unavailable)?;
            if !policy.allows_approved_capability(
                descriptor.plugin_id,
                descriptor.capability,
                &request.permissions,
            ) {
                return Ok(DispatchOutcome::Denied);
            }
            check_active(attempt.context)?;
            ledger
                .admit(intent, target, &binding, request.now)
                .map_err(ledger_category)?
        };
        if admission == InvocationAdmission::Existing {
            return match ledger.replay(intent, target).map_err(ledger_category)? {
                EffectReplay::Confirmed(value) => ConfirmedReference::new(value)
                    .map(DispatchOutcome::Confirmed)
                    .ok_or(ErrorCategory::SideEffectUnknown),
                EffectReplay::NotPublished => Err(ErrorCategory::Unavailable),
                EffectReplay::Unconfirmed => Err(ErrorCategory::SideEffectUnknown),
            };
        }
        let publication = check_active(attempt.context)
            .and_then(|()| ledger.ensure_available().map_err(ledger_category))
            .map_err(PublicationFailure::NotPublished)
            .and_then(|()| publish(key));
        match publication {
            Ok(()) => {}
            Err(PublicationFailure::Uncertain) => return Err(ErrorCategory::SideEffectUnknown),
            Err(PublicationFailure::NotPublished(category)) => {
                ledger
                    .mark_unpublished(intent, target)
                    .map_err(|_| ErrorCategory::SideEffectUnknown)?;
                return Err(category);
            }
        }
        let reference = driver
            .verify_effect(key)
            .map_err(|_| ErrorCategory::SideEffectUnknown)?
            .ok_or(ErrorCategory::SideEffectUnknown)?;
        ledger
            .confirm(intent, target, reference.as_str())
            .map_err(|_| ErrorCategory::SideEffectUnknown)?;
        Ok(DispatchOutcome::Confirmed(reference))
    }

    pub fn capability_request(
        capability: ApprovalCapability,
        context: &CallContext,
    ) -> Result<CapabilityRequest, ErrorCategory> {
        Ok(CapabilityRequest {
            request_id: context.request_id.to_string(),
            subject_id: context.subject_id.to_string(),
            session_id: context
                .session_id
                .as_ref()
                .ok_or(ErrorCategory::Validation)?
                .to_string(),
            turn_id: context
                .turn_id
                .as_ref()
                .ok_or(ErrorCategory::Validation)?
                .to_string(),
            plugin_id: capability.plugin_id,
            plugin_version: capability.plugin_version,
            capability: capability.capability,
            action: capability.action,
            parameter_digest: capability.parameter_digest,
            permissions: capability.permissions,
            risk: match capability.risk {
                ApprovalRisk::High => RiskLevel::High,
                ApprovalRisk::Critical => RiskLevel::Critical,
            },
            policy_version: capability.policy_version,
            now: std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(|_| ErrorCategory::Unavailable)?
                .as_secs(),
        })
    }

    pub fn check_active(context: &CallContext) -> Result<(), ErrorCategory> {
        if context.is_cancelled() {
            return Err(ErrorCategory::Cancelled);
        }
        if std::time::Instant::now() >= context.deadline {
            return Err(ErrorCategory::Timeout);
        }
        Ok(())
    }

    fn ledger_category(error: EffectLedgerError) -> ErrorCategory {
        match error {
            EffectLedgerError::Conflict => ErrorCategory::Conflict,
            EffectLedgerError::Unavailable => ErrorCategory::Unavailable,
        }
    }
}

pub use agent_runtime_contracts::EffectLedger;

/// 代次感知的账本：插件退役后拒绝新的派发与对账。
struct ManagedEffectLedger {
    store: SqliteStore,
    cancellation: cordis_plugin_sdk::GenerationCancellation,
}

impl ManagedEffectLedger {
    fn ensure_active(&self) -> Result<(), agent_runtime_contracts::EffectLedgerError> {
        if self.cancellation.is_cancelled() {
            Err(agent_runtime_contracts::EffectLedgerError::Unavailable)
        } else {
            Ok(())
        }
    }
}

impl EffectLedger for ManagedEffectLedger {
    fn ensure_available(&self) -> Result<(), agent_runtime_contracts::EffectLedgerError> {
        self.ensure_active()?;
        self.store.ensure_available()
    }

    fn admit(
        &self,
        intent: agent_runtime_contracts::ExternalInvocationIntent<'_>,
        target: Option<agent_runtime_contracts::ExternalInvocationTarget<'_>>,
        approval: &authorization_and_approval_contracts::ApprovalBindingRecord<'_>,
        now: u64,
    ) -> Result<
        agent_runtime_contracts::InvocationAdmission,
        agent_runtime_contracts::EffectLedgerError,
    > {
        self.ensure_active()?;
        self.store.admit(intent, target, approval, now)
    }

    fn replay(
        &self,
        intent: agent_runtime_contracts::ExternalInvocationIntent<'_>,
        target: Option<agent_runtime_contracts::ExternalInvocationTarget<'_>>,
    ) -> Result<agent_runtime_contracts::EffectReplay, agent_runtime_contracts::EffectLedgerError>
    {
        self.ensure_active()?;
        self.store.replay(intent, target)
    }

    fn mark_unpublished(
        &self,
        intent: agent_runtime_contracts::ExternalInvocationIntent<'_>,
        target: Option<agent_runtime_contracts::ExternalInvocationTarget<'_>>,
    ) -> Result<(), agent_runtime_contracts::EffectLedgerError> {
        self.ensure_active()?;
        self.store.mark_unpublished(intent, target)
    }

    fn confirm(
        &self,
        intent: agent_runtime_contracts::ExternalInvocationIntent<'_>,
        target: Option<agent_runtime_contracts::ExternalInvocationTarget<'_>>,
        reference: &str,
    ) -> Result<(), agent_runtime_contracts::EffectLedgerError> {
        self.ensure_active()?;
        self.store.confirm(intent, target, reference)
    }

    fn reconcile_candidates(
        &self,
        kind: agent_runtime_contracts::ExternalInvocationKind,
        plugin_id: &str,
        version: &str,
        target: Option<agent_runtime_contracts::ExternalInvocationTarget<'_>>,
    ) -> Result<
        Vec<agent_runtime_contracts::ReconciliationCandidate>,
        agent_runtime_contracts::EffectLedgerError,
    > {
        self.ensure_active()?;
        self.store
            .reconcile_candidates(kind, plugin_id, version, target)
    }

    fn reconcile_packages(
        &self,
        kind: agent_runtime_contracts::ExternalInvocationKind,
        capability: &str,
        action: &str,
    ) -> Result<
        Vec<agent_runtime_contracts::ReconciliationPackage>,
        agent_runtime_contracts::EffectLedgerError,
    > {
        self.ensure_active()?;
        self.store.reconcile_packages(kind, capability, action)
    }

    fn reconcile(
        &self,
        transition: core_contracts::DurableTurnTransition<'_>,
        promotion: Option<core_contracts::DurableTurnTransition<'_>>,
        candidate: &agent_runtime_contracts::ReconciliationCandidate,
        route: agent_runtime_contracts::ReconciliationRoute<'_>,
        reference: &str,
    ) -> Result<(), agent_runtime_contracts::EffectLedgerError> {
        self.ensure_active()?;
        self.store
            .reconcile(transition, promotion, candidate, route, reference)
    }
}

/// 产物插件的装配输入。字段与 v1 保持一致，宿主无需改装配代码。
pub struct ArtifactPluginConfig {
    pub expected_policy: authorization_and_approval_contracts::services::GatewaySourceId,
    pub telemetry: Option<Arc<observability_service_contracts::services::ToolTelemetryService>>,
    pub files: ArtifactFiles,
    pub permissions: BTreeSet<String>,
    pub worker: Option<Arc<dyn tool_execution_contracts::services::ArtifactWorker>>,
    pub instance_lock: Arc<File>,
}

/// mock 产物插件：发布一个没有后端的产物网关。
pub struct ArtifactPlugin;

impl Plugin for ArtifactPlugin {
    type Config = ArtifactPluginConfig;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        "codeagent.tool.artifact"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let _ = (
            &config.expected_policy,
            &config.telemetry,
            &config.files,
            &config.permissions,
            &config.worker,
            &config.instance_lock,
        );
        context.provide(Arc::new(ArtifactGateway::default()))?;
        Ok(())
    }
}

/// mock 副作用账本插件：把 SQLite 存储直接发布为账本服务。
pub struct EffectLedgerPlugin;

impl Plugin for EffectLedgerPlugin {
    type Config = Arc<SqliteStore>;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        <EffectLedgerService as cordis_plugin_sdk::Service>::NAME
    }

    fn prepare(&self, store: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(store)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        store: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let ledger: Arc<dyn EffectLedger> = Arc::new(ManagedEffectLedger {
            store: store.as_ref().clone(),
            cancellation: context.cancellation(),
        });
        context.provide(Arc::new(EffectLedgerService::new(ledger)))?;
        Ok(())
    }
}
