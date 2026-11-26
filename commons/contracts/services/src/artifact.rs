//! 产物写入、证据和副作用门禁的公共接口。
use crate::{GatewayGuard, ToolGatewayBackend};
pub use agent_contracts::artifact::*;
use agent_contracts::{
    ApprovalCapability, ApprovalId, Budget, CallContext, EffectLedger, ErrorCategory,
    KernelTextGateway, TextToolCall, TextToolOutcome,
};
use futures_util::future::BoxFuture;
use std::{fs::File, io, sync::Arc, time::Duration};
pub type ArtifactPublicationLease = Box<dyn Send>;
pub type BeforeArtifactPublish<'a> = Box<dyn FnOnce() -> io::Result<ArtifactPublicationLease> + 'a>;
pub trait ArtifactFileStore: Send + Sync + 'static {
    fn save(
        &self,
        id: &str,
        content: &[u8],
        before_publish: BeforeArtifactPublish<'_>,
    ) -> Result<(), ArtifactPublicationError>;
    fn matches(&self, id: &str, digest: &str) -> io::Result<bool>;
}
#[derive(Clone)]
pub struct ArtifactFiles(Arc<dyn ArtifactFileStore>);
impl ArtifactFiles {
    pub fn new(backend: impl ArtifactFileStore) -> Self {
        Self(Arc::new(backend))
    }
    pub fn save<T: Send + 'static>(
        &self,
        id: &str,
        content: &[u8],
        before_publish: impl FnOnce() -> io::Result<T>,
    ) -> Result<(), ArtifactPublicationError> {
        if content.len() > MAX_ARTIFACT_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "artifact exceeds the size limit",
            )
            .into());
        }
        self.0.save(
            id,
            content,
            Box::new(move || {
                before_publish().map(|permit| Box::new(permit) as ArtifactPublicationLease)
            }),
        )
    }
    pub fn matches(&self, id: &str, digest: &str) -> io::Result<bool> {
        self.0.matches(id, digest)
    }
}
pub trait ArtifactWorker: Send + Sync + 'static {
    fn descriptor(&self) -> EffectDescriptor<'_>;
    fn publication_permit(&self, context: &CallContext) -> Result<File, ErrorCategory>;
    fn verify_digest(
        &self,
        context: &CallContext,
        invocation_id: &str,
        digest: &str,
    ) -> Result<(), ErrorCategory>;
}
pub trait EffectEnvironment {
    fn effect_ledger(&self) -> Option<&dyn EffectLedger>;
    fn lock_policy(&self) -> Option<GatewayGuard<'_>>;
}
pub trait ArtifactBackend: ToolGatewayBackend {
    fn close_and_drain(&self, allowance: Duration) -> BoxFuture<'_, io::Result<()>>;
    fn runtime_files(&self) -> Option<ArtifactFiles>;
    fn current_evidence(&self) -> Option<Arc<dyn EffectEvidence + Send + Sync>>;
}
#[derive(Clone, Default)]
pub struct ArtifactGateway(Option<Arc<dyn ArtifactBackend>>);
impl ArtifactGateway {
    pub fn from_backend(backend: impl ArtifactBackend) -> Self {
        Self(Some(Arc::new(backend)))
    }
    pub async fn close_and_drain(&self, allowance: Duration) -> io::Result<()> {
        if let Some(backend) = &self.0 {
            backend.close_and_drain(allowance).await?;
        }
        Ok(())
    }
    pub fn runtime_files(&self) -> Option<ArtifactFiles> {
        self.0.as_ref()?.runtime_files()
    }
    pub fn current_evidence(&self) -> Option<Arc<dyn EffectEvidence + Send + Sync>> {
        self.0.as_ref()?.current_evidence()
    }
}
impl cordis_kernel::Service for ArtifactGateway {
    const NAME: &'static str = "codeagent.tool.artifact";
}
impl KernelTextGateway for ArtifactGateway {
    async fn invoke(
        &self,
        call: &TextToolCall,
        approval: Option<&ApprovalId>,
        context: CallContext,
    ) -> Result<TextToolOutcome, ErrorCategory> {
        match &self.0 {
            Some(backend) => backend.invoke(call, approval, context).await,
            None => Ok(TextToolOutcome::Denied),
        }
    }
    async fn invoke_for_turn(
        &self,
        call: &TextToolCall,
        approval: Option<&ApprovalId>,
        context: CallContext,
        version: i64,
        budget: Budget,
    ) -> Result<TextToolOutcome, ErrorCategory> {
        match &self.0 {
            Some(backend) => {
                backend
                    .invoke_for_turn(call, approval, context, version, budget)
                    .await
            }
            None => Ok(TextToolOutcome::Denied),
        }
    }
    fn approval_capability(
        &self,
        call: &TextToolCall,
        context: &CallContext,
    ) -> Option<ApprovalCapability> {
        self.0.as_ref()?.approval_capability(call, context)
    }
}
