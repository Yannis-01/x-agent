//! 独立发行质量认证。认证签名与插件包签名使用独立信任角色和签名域。

use crate::{TrustedKeyRing, VerificationError};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

mod evidence;
#[cfg(test)]
#[path = "../tests/unit/certification/tests.rs"]
mod tests;

pub use evidence::{
    CertificationChecks, CertificationReport, CertificationRisk, CertificationSubject,
};

const FORMAT: u8 = 1;
const DOMAIN: &[u8] = b"codeagent.plugin.certification.v1\0";
const MAX_REPORT_BYTES: usize = 1024 * 1024;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CertificationReceipt {
    pub format_version: u8,
    pub authority_key_id: String,
    pub subject: CertificationSubject,
    pub report_id: String,
    pub report_sha256: String,
    pub issued_at_unix_seconds: u64,
    pub expires_at_unix_seconds: u64,
}

#[derive(Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum CertificationStatus {
    Certified,
    RecertificationRequired { reasons: Vec<RecertificationReason> },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RecertificationReason {
    PluginReleaseChanged,
    DependencyLockChanged,
    RuntimeLockChanged,
    HostContractChanged,
    PermissionSetChanged,
    RiskChanged,
    OutsideValidityWindow,
}

#[derive(Debug, Error)]
pub enum CertificationError {
    #[error("invalid certification evidence")]
    InvalidEvidence,
    #[error("certification report does not describe the exact verified plugin and environment")]
    ReportSubjectMismatch,
    #[error("certification report or its retained bytes do not match the signed receipt")]
    ReportDigestMismatch,
    #[error("plugin does not meet the host compatibility profile")]
    IncompatibleHost,
    #[error("certified risk would be below the manifest minimum")]
    RiskTooLow,
    #[error("invalid certification authority or validity interval")]
    InvalidReceipt,
    #[error("failed to encode canonical certification data")]
    Serialization(#[from] serde_json::Error),
    #[error("certification authority signature rejected: {0}")]
    Signature(#[from] VerificationError),
}

impl CertificationReceipt {
    /// CI 报告必须绑定精确的已验证工件和认证环境，签名仍由发行权威完成。
    pub fn issue_draft(
        subject: CertificationSubject,
        authority_key_id: &str,
        report_bytes: &[u8],
        issued_at_unix_seconds: u64,
        expires_at_unix_seconds: u64,
    ) -> Result<Self, CertificationError> {
        let report = parse_report(report_bytes)?;
        if report.subject != subject {
            return Err(CertificationError::ReportSubjectMismatch);
        }
        let draft = Self {
            format_version: FORMAT,
            authority_key_id: authority_key_id.to_owned(),
            subject,
            report_id: report.report_id,
            report_sha256: checksum(report_bytes),
            issued_at_unix_seconds,
            expires_at_unix_seconds,
        };
        draft.validate()?;
        Ok(draft)
    }

    pub fn signing_message(&self) -> Result<Vec<u8>, CertificationError> {
        self.validate()?;
        let mut message = DOMAIN.to_vec();
        message.extend(serde_json::to_vec(self)?);
        Ok(message)
    }

    /// 先鉴别签名和原报告，再区分过期或上下文变化。坏签名不能伪装成可复认证的回执。
    pub fn verify(
        &self,
        signature: &[u8],
        authority: &TrustedKeyRing,
        certified_report: &[u8],
        current: &CertificationSubject,
        now_unix_seconds: u64,
    ) -> Result<CertificationStatus, CertificationError> {
        authority.verify(&self.authority_key_id, &self.signing_message()?, signature)?;
        let report = parse_report(certified_report)?;
        if report.subject != self.subject
            || report.report_id != self.report_id
            || checksum(certified_report) != self.report_sha256
        {
            return Err(CertificationError::ReportDigestMismatch);
        }
        let mut reasons = self.subject.changes(current);
        if !(self.issued_at_unix_seconds..self.expires_at_unix_seconds).contains(&now_unix_seconds)
        {
            reasons.push(RecertificationReason::OutsideValidityWindow);
        }
        if reasons.is_empty() {
            Ok(CertificationStatus::Certified)
        } else {
            Ok(CertificationStatus::RecertificationRequired { reasons })
        }
    }

    fn validate(&self) -> Result<(), CertificationError> {
        if self.format_version != FORMAT
            || !identifier(&self.authority_key_id)
            || !identifier(&self.report_id)
            || !valid_digest(&self.report_sha256)
            || self.issued_at_unix_seconds == 0
            || self.issued_at_unix_seconds >= self.expires_at_unix_seconds
        {
            return Err(CertificationError::InvalidReceipt);
        }
        self.subject.validate()
    }
}

fn parse_report(bytes: &[u8]) -> Result<CertificationReport, CertificationError> {
    if bytes.is_empty() || bytes.len() > MAX_REPORT_BYTES {
        return Err(CertificationError::InvalidEvidence);
    }
    let report: CertificationReport = serde_json::from_slice(bytes)?;
    if report.format_version != FORMAT || !identifier(&report.report_id) || !report.checks.passed()
    {
        return Err(CertificationError::InvalidEvidence);
    }
    report.subject.validate()?;
    Ok(report)
}

fn checksum(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn valid_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn identifier(value: &str) -> bool {
    (1..=128).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_'))
}
