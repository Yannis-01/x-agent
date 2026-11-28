//! 可信 Session 导出投影与持久发布审计的端口。

use crate::SessionArtifactEvidence;
use std::fmt;

#[derive(Clone, Copy)]
pub struct SessionExportQuery<'a> {
    pub session: &'a str,
    pub owner: &'a str,
    pub version: i64,
    pub maximum: usize,
}

pub struct ExportAttachment {
    pub digest: String,
    pub size: usize,
    pub media_type: String,
}

impl SessionArtifactEvidence {
    pub fn export_path(&self) -> String {
        format!("attachments/artifacts/{}.txt", self.artifact_id)
    }
}

pub struct SessionExportSnapshot {
    pub session: String,
    pub owner: String,
    pub version: i64,
    pub files: Vec<(&'static str, Vec<u8>)>,
    pub attachments: Vec<ExportAttachment>,
    pub artifacts: Vec<SessionArtifactEvidence>,
    pub remaining_content_bytes: usize,
    pub digest: [u8; 32],
}

pub struct SessionExportAudit<'a> {
    pub session: &'a str,
    pub owner: &'a str,
    pub version: i64,
    pub maximum: usize,
    pub key_digest: &'a str,
    pub command_digest: &'a str,
    pub view_digest: &'a [u8; 32],
    pub zip_digest: &'a str,
}

#[derive(Debug, PartialEq, Eq)]
pub struct SessionExportReceipt {
    pub session: String,
    pub owner: String,
    pub key_digest: String,
    pub zip_digest: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionExportError {
    NotFound,
    Conflict,
    Unavailable,
}

impl fmt::Display for SessionExportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NotFound => "session or export not found",
            Self::Conflict => "session export version, contents or size conflicts",
            Self::Unavailable => "session export unavailable",
        })
    }
}

impl std::error::Error for SessionExportError {}

pub trait SessionExportStore: Send + Sync {
    /// 在同一读事务检查主体、版本、投影摘要和已提交幂等键。
    fn begin_export(
        &self,
        query: SessionExportQuery<'_>,
        key_digest: &str,
    ) -> Result<[u8; 32], SessionExportError>;

    fn read_export(
        &self,
        query: SessionExportQuery<'_>,
    ) -> Result<SessionExportSnapshot, SessionExportError>;

    /// 在持久写事务复核主体、版本和内容摘要，返回已提交的发布审计回执。
    fn commit_export(
        &self,
        audit: SessionExportAudit<'_>,
    ) -> Result<SessionExportReceipt, SessionExportError>;

    /// 已准备的确认和下载句柄每次使用前都重新核对所有者。
    fn authorize_export(&self, session: &str, owner: &str) -> Result<(), SessionExportError>;
}
