//! 已校验的本机 Worker 只能确认内容摘要，宿主拥有实际文件写入边界。

use super::{artifact::PERMISSION, effect::EffectDescriptor};
use crate::{
    text_tool_wire::read_only_envelope,
    worker_route::{VerifiedWorkerRoute, cancelled, category},
};
use agent_runtime_contracts::ExternalInvocationKind;
use codeagent_plugin_sandbox_isolation::executor::{SAVE_NOTE_CAPABILITY, SaveNoteVerifier};
use core_contracts::{CallContext, ErrorCategory};
use sha2::{Digest, Sha256};
use tokio::{runtime::Handle, time::Instant};

pub(super) const ACTION: &str = "save_note";
const POLICY_PREFIX: &str = "codeagent.executor.save_note.v1";

#[derive(Clone)]
pub(crate) struct WorkerArtifactDriver {
    runtime: Handle,
    route: VerifiedWorkerRoute,
    verifier: SaveNoteVerifier,
    package_digest: String,
    policy_version: String,
}

impl WorkerArtifactDriver {
    pub(super) fn publication_permit(
        &self,
        context: &CallContext,
    ) -> Result<std::fs::File, ErrorCategory> {
        self.route.publication_permit(context)
    }

    pub(crate) fn new(route: VerifiedWorkerRoute) -> Self {
        let package_digest = hex::encode(route.identity.config_digest);
        // 审批绑定会包含策略版本。相同插件 ID 和版本的不同工件不能沿用旧审批。
        let policy_version = artifact_policy_version(&package_digest);
        let verifier = SaveNoteVerifier::new(route.remote.clone());
        Self {
            runtime: Handle::current(),
            route,
            verifier,
            package_digest,
            policy_version,
        }
    }

    pub(crate) fn fingerprint(&self) -> [u8; 32] {
        let mut hash = Sha256::new();
        hash.update(b"codeagent.worker-executor.save-note.v1\0");
        hash.update(self.route.identity.config_digest);
        hash.finalize().into()
    }

    pub(super) fn descriptor(&self) -> EffectDescriptor<'_> {
        artifact_descriptor(
            self.route.identity.plugin_id.as_ref(),
            self.route.identity.plugin_version.as_ref(),
            &self.package_digest,
            &self.policy_version,
        )
    }

    pub(super) fn verify_digest(
        &self,
        runtime: &Handle,
        context: &CallContext,
        invocation_id: &str,
        digest: &str,
    ) -> Result<(), ErrorCategory> {
        self.route.validate(context)?;
        let mut request =
            read_only_envelope(Vec::new(), invocation_id, context, SAVE_NOTE_CAPABILITY)?;
        // 账本的调用身份用于这次外部传输的幂等键，取消仍使用独立随机令牌。
        request.idempotency_key = invocation_id.to_owned();
        runtime
            .block_on(self.verifier.verify(
                request,
                digest,
                Instant::from_std(context.deadline),
                cancelled(context),
            ))
            .map_err(category)?;
        // 调用期间连接或活动版本可能退出，旧实例的回执不能授权宿主发布。
        self.route.validate(context)
    }
}

pub(super) fn artifact_policy_version(package_digest: &str) -> String {
    format!("{POLICY_PREFIX}:{package_digest}")
}

pub(super) fn artifact_descriptor<'a>(
    plugin_id: &'a str,
    plugin_version: &'a str,
    package_digest: &'a str,
    policy_version: &'a str,
) -> EffectDescriptor<'a> {
    EffectDescriptor {
        kind: ExternalInvocationKind::Executor,
        plugin_id,
        plugin_version,
        capability: SAVE_NOTE_CAPABILITY,
        action: ACTION,
        required_permissions: &[PERMISSION],
        policy_version,
        package_digest: Some(package_digest),
    }
}

impl tool_execution_contracts::services::ArtifactWorker for WorkerArtifactDriver {
    fn descriptor(&self) -> EffectDescriptor<'_> {
        self.descriptor()
    }
    fn publication_permit(&self, context: &CallContext) -> Result<std::fs::File, ErrorCategory> {
        self.publication_permit(context)
    }
    fn verify_digest(
        &self,
        context: &CallContext,
        invocation: &str,
        digest: &str,
    ) -> Result<(), ErrorCategory> {
        self.verify_digest(&self.runtime, context, invocation, digest)
    }
}
