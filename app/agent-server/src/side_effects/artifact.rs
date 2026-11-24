//! 内建文本产物能力。应用只接受受控模型协议中的固定操作。

use super::{
    activity::{DispatchActivity, DispatchLease},
    effect::{
        self, ApprovedEffect, ConfirmedReference, DispatchOutcome, EffectDescriptor,
        EffectEvidence, EffectKey, PublicationFailure,
    },
    files::{ArtifactFiles, MAX_ARTIFACT_BYTES, hash},
    worker::WorkerArtifactDriver,
};
use crate::{InstalledPluginInventory, ServerState, observability::tool_metrics};
use agent_contracts::{ApprovalId, CallContext, ErrorCategory, ExternalInvocationKind};
use agent_kernel::{
    ApprovalCapability, ApprovalRisk, Budget, KernelTextGateway, TextOperation, TextToolCall,
    TextToolOutcome,
};
use agent_storage_sqlite::ArtifactPublicationError;
use cordis_kernel::GenerationCancellation;
use std::{
    collections::BTreeSet,
    fs::File,
    io,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::time::Instant;

mod native;
pub(crate) use native::ArtifactPlugin;

pub(super) const PLUGIN_ID: &str = "codeagent.tool.artifact";
pub(super) const PLUGIN_VERSION: &str = env!("CARGO_PKG_VERSION");
pub(super) const PERMISSION: &str = "artifact:write";
const POLICY_VERSION: &str = "codeagent.artifact.v1";

#[derive(Clone, Default)]
pub struct ArtifactGateway(Option<Arc<ArtifactRuntime>>);

struct ArtifactRuntime {
    state: ServerState,
    files: ArtifactFiles,
    permissions: BTreeSet<String>,
    worker: Option<WorkerArtifactDriver>,
    activity: Arc<DispatchActivity>,
    generation: GenerationCancellation,
    drain_deadline: Mutex<Option<Instant>>,
    // 取消等待不会中断已经开始的阻塞写入。保持锁直至写入任务退出。
    _instance_lock: Arc<File>,
}

pub(crate) struct PreparedArtifactGateway {
    files: ArtifactFiles,
    permissions: BTreeSet<String>,
    instance_lock: Arc<File>,
}

impl PreparedArtifactGateway {
    pub(super) fn open(
        state: &ServerState,
        data_dir: &Path,
        instance_lock: Arc<File>,
    ) -> io::Result<Self> {
        let files = ArtifactFiles::open(data_dir)?;
        let permissions = BTreeSet::from([PERMISSION.to_owned()]);
        state
            .lock_policy()
            .ok_or_else(|| io::Error::other("capability policy unavailable"))?
            .register_permissions(PLUGIN_ID, permissions.clone());
        Ok(Self {
            files,
            permissions,
            instance_lock,
        })
    }

    /// 复用预检时固定的目录和权限，启动提交前完成可能失败的策略注册。
    pub(crate) fn attach(
        self,
        state: ServerState,
        worker: Option<WorkerArtifactDriver>,
    ) -> io::Result<native::ArtifactPluginConfig> {
        if let Some(worker) = &worker {
            state
                .lock_policy()
                .ok_or_else(|| io::Error::other("capability policy unavailable"))?
                .register_permissions(worker.descriptor().plugin_id, self.permissions.clone());
        }
        Ok(native::ArtifactPluginConfig {
            state,
            files: self.files,
            permissions: self.permissions,
            worker,
            instance_lock: self.instance_lock,
        })
    }
}

impl ArtifactGateway {
    pub(crate) fn settle_startup_effects(
        &self,
        state: &ServerState,
        data_dir: &Path,
        inventory: Option<&InstalledPluginInventory>,
    ) {
        let files = if let Some(runtime) = &self.0 {
            runtime.files.clone()
        } else {
            // 配置停用只禁止新调用。既有副作用使用已核验目录，不创建新文件。
            if std::fs::symlink_metadata(data_dir.join("artifacts"))
                .is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
            {
                return;
            }
            match ArtifactFiles::open_existing(data_dir) {
                Ok(files) => files,
                Err(error) => {
                    tracing::warn!(kind = ?error.kind(), reason = "artifact_reconciliation_directory_unavailable", "effect reconciliation deferred");
                    return;
                }
            }
        };
        super::recovery::settle_confirmed_effects(state, &files);
        if let Some(runtime) = self.0.as_ref().filter(|runtime| runtime.worker.is_some()) {
            super::recovery::settle_confirmed_effects(state, runtime.as_ref());
        }
        if let Some(inventory) = inventory {
            super::historical_worker::settle(state, &files, inventory);
        }
    }

    /// 即使等待任务异常退出，也必须等底层文件和账本工作退场才能发布正常停机。
    pub(crate) async fn close_and_drain(&self, allowance: Duration) -> io::Result<()> {
        if let Some(runtime) = &self.0 {
            runtime.close_and_drain(allowance).await?;
        }
        Ok(())
    }
}

impl KernelTextGateway for ArtifactGateway {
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
        tool_metrics::observe(
            telemetry,
            self.invoke_artifact(call, approval, context, turn_version, budget),
        )
        .await
    }
}

impl ArtifactGateway {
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

    async fn close_and_drain(&self, allowance: Duration) -> io::Result<()> {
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
                    .verify_digest(
                        &tokio::runtime::Handle::current(),
                        context,
                        key.invocation_id,
                        key.request_digest,
                    )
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

impl EffectEvidence for ArtifactFiles {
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
        if !self.matches(key.invocation_id, key.request_digest)? {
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
        self.worker
            .as_ref()
            .map_or_else(|| self.files.descriptor(), WorkerArtifactDriver::descriptor)
    }

    fn verify_effect(&self, key: EffectKey<'_>) -> io::Result<Option<ConfirmedReference>> {
        self.files.verify_effect(key)
    }
}

#[cfg(test)]
#[path = "../../tests/unit/side_effects/artifact/tests.rs"]
mod tests;
