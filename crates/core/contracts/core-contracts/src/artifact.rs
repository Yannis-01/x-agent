use crate::{
    ApprovalCapability, ApprovalId, Budget, CallContext, ErrorCategory, ExternalInvocationKind,
    ExternalInvocationTarget,
};
use std::io;
/// 发布前已清理暂存文件时可确认未发布。发布、刷盘或暂存清理失败需对账。
#[derive(Debug, thiserror::Error)]
pub enum ArtifactPublicationError {
    #[error("artifact was not published")]
    NotPublished(#[source] std::io::Error),
    #[error("artifact publication could not be confirmed")]
    Uncertain(#[source] std::io::Error),
}

impl From<std::io::Error> for ArtifactPublicationError {
    fn from(error: std::io::Error) -> Self {
        Self::NotPublished(error)
    }
}

#[derive(Clone, Copy)]
pub struct EffectKey<'a> {
    pub invocation_id: &'a str,
    pub request_digest: &'a str,
}

/// 可返回给协调器的有界引用，正文和本机路径由驱动留在各自的存储中。
pub struct ConfirmedReference(String);

impl ConfirmedReference {
    pub fn new(reference: String) -> Option<Self> {
        (!reference.is_empty()
            && reference.len() <= 512
            && reference.bytes().all(|byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b':')
            }))
        .then_some(Self(reference))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn into_string(self) -> String {
        self.0
    }
}

/// 当前驱动只能确认同种类、同插件和版本的调用。查询证据不能重新执行副作用。
pub trait EffectEvidence {
    fn descriptor(&self) -> EffectDescriptor<'_>;
    fn verify_effect(&self, key: EffectKey<'_>) -> io::Result<Option<ConfirmedReference>>;
}

#[derive(Clone, Copy)]
pub struct EffectDescriptor<'a> {
    pub kind: ExternalInvocationKind,
    pub plugin_id: &'a str,
    pub plugin_version: &'a str,
    pub capability: &'static str,
    pub action: &'static str,
    pub required_permissions: &'static [&'static str],
    pub policy_version: &'a str,
    pub package_digest: Option<&'a str>,
}

impl<'a> EffectDescriptor<'a> {
    pub fn target(self) -> Option<ExternalInvocationTarget<'a>> {
        Some(ExternalInvocationTarget {
            package_digest: self.package_digest?,
            capability: self.capability,
            action: self.action,
        })
    }
}

pub struct ApprovedEffect<'a> {
    pub capability: ApprovalCapability,
    pub approval: &'a ApprovalId,
    pub context: &'a CallContext,
    pub turn_version: i64,
    pub budget: Budget,
}

pub enum DispatchOutcome {
    Confirmed(ConfirmedReference),
    Denied,
}

pub enum PublicationFailure {
    NotPublished(ErrorCategory),
    Uncertain,
}

pub const MAX_ARTIFACT_BYTES: usize = 16 * 1024;
