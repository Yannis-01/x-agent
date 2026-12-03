//! 内建文本产物能力。应用只接受受控模型协议中的固定操作。

use super::{
    activity::{DispatchActivity, DispatchLease},
    dispatch::{
        self as effect, ApprovedEffect, ConfirmedReference, DispatchOutcome, EffectDescriptor,
        EffectEvidence, EffectKey, PublicationFailure,
    },
};
use agent_runtime_contracts::ExternalInvocationKind;
use authorization_and_approval_contracts::services::{GatewayGuard, PolicyService};
use cordis_plugin_sdk::GenerationCancellation;
use core_contracts::{
    ApprovalCapability, ApprovalRisk, Budget, KernelTextGateway, TextOperation, TextToolCall,
    TextToolOutcome,
};
use core_contracts::{ApprovalId, CallContext, ErrorCategory};
use observability_service_contracts::services::ToolTelemetryService;
use session_management_contracts::services::EffectLedgerService;
use std::{
    collections::BTreeSet,
    fs::File,
    io,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::time::Instant;
use tool_execution_contracts::artifact::ArtifactPublicationError;
use tool_execution_contracts::artifact::MAX_ARTIFACT_BYTES;
use tool_execution_contracts::services::{ArtifactFiles, ArtifactWorker, EffectEnvironment};

pub const PLUGIN_ID: &str = "codeagent.tool.artifact";
pub const PLUGIN_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const PERMISSION: &str = "artifact:write";
const POLICY_VERSION: &str = "codeagent.artifact.v1";

#[derive(Clone, Default)]
pub(crate) struct ManagedArtifactGateway(pub(crate) Option<Arc<ArtifactRuntime>>);

pub(crate) struct ArtifactRuntime {
    pub(crate) state: ArtifactContext,
    pub(crate) files: ArtifactFiles,
    pub(crate) permissions: BTreeSet<String>,
    pub(crate) worker: Option<Arc<dyn ArtifactWorker>>,
    pub(crate) activity: Arc<DispatchActivity>,
    pub(crate) generation: GenerationCancellation,
    pub(crate) drain_deadline: Mutex<Option<Instant>>,
    // 取消等待不会中断已经开始的阻塞写入。保持锁直至写入任务退出。
    pub(crate) _instance_lock: Arc<File>,
}

impl ManagedArtifactGateway {
    /// 即使等待任务异常退出，也必须等底层文件和账本工作退场才能发布正常停机。
    pub(crate) async fn close_and_drain(&self, allowance: Duration) -> io::Result<()> {
        if let Some(runtime) = &self.0 {
            runtime.close_and_drain(allowance).await?;
        }
        Ok(())
    }
}

impl KernelTextGateway for ManagedArtifactGateway {
    async fn invoke(
        &self,
        _call: &TextToolCall,
        _approval: Option<&ApprovalId>,
        _context: CallContext,
    ) -> Result<TextToolOutcome, ErrorCategory> {
        // 旧入口没有执行版本，不能派发副作用。
        Ok(TextToolOutcome::Denied)
    }

    fn approval_capability(
        &self,
        call: &TextToolCall,
        ctx: &CallContext,
    ) -> Option<ApprovalCapability> {
        let runtime = self.0.as_ref()?;
        if !runtime.is_accepting()
            || call.operation != TextOperation::SaveArtifact
            || call.text.len() > MAX_ARTIFACT_BYTES
            || ctx.turn_id.is_none()
            || ctx.session_id.is_none()
            || ctx.workspace_id.is_none()
        {
            return None;
        }
        let policy = runtime.state.lock_policy()?;
        let descriptor = runtime.descriptor();
        (runtime.is_accepting()
            && policy.allows_approved_capability(
                descriptor.plugin_id,
                descriptor.capability,
                &runtime.permissions,
            ))
        .then(|| ApprovalCapability {
            plugin_id: descriptor.plugin_id.to_owned(),
            plugin_version: descriptor.plugin_version.to_owned(),
            capability: descriptor.capability.to_owned(),
            action: descriptor.action.to_owned(),
            parameter_digest: hash(call.text.as_bytes()),
            permissions: runtime.permissions.clone(),
            risk: ApprovalRisk::High,
            policy_version: descriptor.policy_version.to_owned(),
        })
    }

    async fn invoke_for_turn(
        &self,
        call: &TextToolCall,
        approval: Option<&ApprovalId>,
        context: CallContext,
        turn_version: i64,
        budget: Budget,
    ) -> Result<TextToolOutcome, ErrorCategory> {
        if call.operation != TextOperation::SaveArtifact {
            return Ok(TextToolOutcome::Denied);
        }
        let telemetry = self
            .0
            .as_ref()
            .and_then(|runtime| runtime.state.tool_telemetry());
        observe_tool(
            telemetry,
            self.invoke_artifact(call, approval, context, turn_version, budget),
        )
        .await
    }
}

impl ManagedArtifactGateway {
    async fn invoke_artifact(
        &self,
        call: &TextToolCall,
        approval: Option<&ApprovalId>,
        context: CallContext,
        turn_version: i64,
        budget: Budget,
    ) -> Result<TextToolOutcome, ErrorCategory> {
        let Some((runtime, capability)) = self
            .0
            .as_ref()
            .zip(self.approval_capability(call, &context))
        else {
            return Ok(TextToolOutcome::Denied);
        };
        if let Some(approval) = approval {
            let active = runtime.admit()?;
            let runtime = runtime.clone();
            let content = call.text.clone();
            let approval = approval.clone();
            return tokio::task::spawn_blocking(move || {
                let _active = active;
                let attempt = ApprovedEffect {
                    capability,
                    approval: &approval,
                    context: &context,
                    turn_version,
                    budget,
                };
                runtime.dispatch(attempt, content)
            })
            .await
            .map_err(|_| ErrorCategory::SideEffectUnknown)?;
        }
        let mut nonce = [0; 16];
        getrandom::fill(&mut nonce).map_err(|_| ErrorCategory::Unavailable)?;
        Ok(TextToolOutcome::ApprovalRequired(ApprovalId::from(
            format!("approval-turn-{}", hex::encode(nonce)),
        )))
    }
}

impl ArtifactRuntime {
    fn is_accepting(&self) -> bool {
        !self.generation.is_cancelled()
            && self
                .drain_deadline
                .lock()
                .is_ok_and(|deadline| deadline.is_none())
            && self
                .state
                .effect_ledger()
                .is_some_and(|ledger| ledger.ensure_available().is_ok())
    }

    fn admit(&self) -> Result<DispatchLease, ErrorCategory> {
        let lease = self.activity.admit()?;
        // 领取租约后复核代次。已接纳的写入继续持有租约并参与排空。
        if !self.is_accepting() {
            return Err(ErrorCategory::Cancelled);
        }
        Ok(lease)
    }

    pub(crate) async fn close_and_drain(&self, allowance: Duration) -> io::Result<()> {
        let now = Instant::now();
        let requested = now.checked_add(allowance).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "artifact drain deadline overflow",
            )
        })?;
        let deadline = {
            let mut shared = self
                .drain_deadline
                .lock()
                .map_err(|_| io::Error::other("artifact drain deadline unavailable"))?;
            // 产品关停和 Fiber 清理共用截止点。超时的写入保持实例锁，清理不增加一个新窗口。
            let deadline = shared.map_or(requested, |current| current.min(requested));
            *shared = Some(deadline);
            deadline
        };
        self.activity
            .close_and_drain(deadline.saturating_duration_since(Instant::now()))
            .await
    }

    fn dispatch(
        &self,
        attempt: ApprovedEffect<'_>,
        content: String,
    ) -> Result<TextToolOutcome, ErrorCategory> {
        let context = attempt.context;
        match effect::dispatch(&self.state, attempt, self, |key| {
            if let Some(worker) = &self.worker {
                // 此阶段只传摘要。即使 Worker 失联，也没有发布宿主文件。
                worker
                    .verify_digest(context, key.invocation_id, key.request_digest)
                    .map_err(PublicationFailure::NotPublished)?;
            }
            let mut publication_denial = None;
            self.files
                .save(key.invocation_id, content.as_bytes(), || {
                    let permit = (|| {
                        // 保持撤销发布锁直到宿主原子发布完毕。拿锁后再次核对取消和时限。
                        let permit = self
                            .worker
                            .as_ref()
                            .map(|worker| worker.publication_permit(context))
                            .transpose()?;
                        effect::check_active(context)?;
                        Ok(permit)
                    })();
                    permit.map_err(|error| {
                        publication_denial = Some(error);
                        io::Error::other("artifact publication denied")
                    })
                })
                .map_err(|error| match error {
                    ArtifactPublicationError::NotPublished(_) => PublicationFailure::NotPublished(
                        publication_denial
                            .or_else(|| effect::check_active(context).err())
                            .unwrap_or(ErrorCategory::Unavailable),
                    ),
                    ArtifactPublicationError::Uncertain(_) => PublicationFailure::Uncertain,
                })
        })? {
            DispatchOutcome::Confirmed(reference) => {
                Ok(TextToolOutcome::Completed(reference.into_string()))
            }
            DispatchOutcome::Denied => Ok(TextToolOutcome::Denied),
        }
    }
}

impl EffectEvidence for FileEvidence {
    fn descriptor(&self) -> EffectDescriptor<'_> {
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

impl EffectEvidence for ArtifactRuntime {
    fn descriptor(&self) -> EffectDescriptor<'_> {
        if let Some(worker) = &self.worker {
            worker.descriptor()
        } else {
            file_descriptor()
        }
    }

    fn verify_effect(&self, key: EffectKey<'_>) -> io::Result<Option<ConfirmedReference>> {
        FileEvidence(self.files.clone()).verify_effect(key)
    }
}

pub fn hash(bytes: &[u8]) -> String {
    use sha2::Digest;
    format!("{:x}", sha2::Sha256::digest(bytes))
}
pub(crate) struct ArtifactContext {
    pub(crate) policy: Arc<PolicyService>,
    pub(crate) ledger: Arc<EffectLedgerService>,
    pub(crate) telemetry: Option<Arc<ToolTelemetryService>>,
}
impl ArtifactContext {
    fn tool_telemetry(&self) -> Option<&ToolTelemetryService> {
        self.telemetry.as_deref()
    }
}
impl EffectEnvironment for ArtifactContext {
    fn effect_ledger(&self) -> Option<&dyn agent_runtime_contracts::EffectLedger> {
        Some(self.ledger.as_ref())
    }
    fn lock_policy(&self) -> Option<GatewayGuard<'_>> {
        self.policy.lock()
    }
}
pub struct FileEvidence(pub ArtifactFiles);
pub fn artifact_evidence(files: ArtifactFiles) -> FileEvidence {
    FileEvidence(files)
}
fn file_descriptor() -> EffectDescriptor<'static> {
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
async fn observe_tool(
    selection: Option<&ToolTelemetryService>,
    operation: impl Future<Output = Result<TextToolOutcome, ErrorCategory>>,
) -> Result<TextToolOutcome, ErrorCategory> {
    let started = std::time::Instant::now();
    let result = operation.await;
    if let Some(selection) = selection {
        let outcome = match &result {
            Ok(TextToolOutcome::Completed(_)) => "completed",
            Ok(TextToolOutcome::Denied) => "permission_denied",
            Ok(TextToolOutcome::ApprovalRequired(_)) => "approval_required",
            Err(category) => category.code(),
        };
        selection.record(started.elapsed(), outcome);
    }
    result
}
pub(crate) struct ManagedArtifactApi(pub(crate) ManagedArtifactGateway);
impl tool_execution_contracts::services::ToolGatewayBackend for ManagedArtifactApi {
    fn invoke<'a>(
        &'a self,
        call: &'a TextToolCall,
        approval: Option<&'a ApprovalId>,
        context: CallContext,
    ) -> tool_execution_contracts::services::ToolFuture<'a> {
        Box::pin(self.0.invoke(call, approval, context))
    }
    fn invoke_for_turn<'a>(
        &'a self,
        call: &'a TextToolCall,
        approval: Option<&'a ApprovalId>,
        context: CallContext,
        version: i64,
        budget: Budget,
    ) -> tool_execution_contracts::services::ToolFuture<'a> {
        Box::pin(
            self.0
                .invoke_for_turn(call, approval, context, version, budget),
        )
    }
    fn approval_capability(
        &self,
        call: &TextToolCall,
        context: &CallContext,
    ) -> Option<ApprovalCapability> {
        self.0.approval_capability(call, context)
    }
}
impl tool_execution_contracts::services::ArtifactBackend for ManagedArtifactApi {
    fn close_and_drain(
        &self,
        allowance: Duration,
    ) -> futures_util::future::BoxFuture<'_, io::Result<()>> {
        Box::pin(self.0.close_and_drain(allowance))
    }
    fn runtime_files(&self) -> Option<ArtifactFiles> {
        Some(self.0.0.as_ref()?.files.clone())
    }
    fn current_evidence(&self) -> Option<Arc<dyn EffectEvidence + Send + Sync>> {
        Some(self.0.0.as_ref()?.clone())
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/v1/effects/artifact/tests.rs"]
mod tests;
