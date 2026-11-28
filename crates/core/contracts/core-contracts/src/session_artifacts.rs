//! 托管会话产物的可信发布证据读端口。

use serde::Serialize;
use std::{error::Error, fmt};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SessionArtifactScope<'a> {
    pub session_id: &'a str,
    pub owner_id: &'a str,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct SessionArtifactEvidence {
    pub artifact_id: String,
    pub content_digest: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ArtifactReadError {
    NotFound,
    Conflict,
    Unavailable,
}

impl fmt::Display for ArtifactReadError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::NotFound => "session or artifact not found",
            Self::Conflict => "artifact publication evidence could not be verified",
            Self::Unavailable => "session artifacts unavailable",
        })
    }
}

impl Error for ArtifactReadError {}

pub trait SessionArtifactReader: Send + Sync {
    /// 在同一读视图核对所有者和已发布证据，按产物标识排序。
    fn list_artifacts(
        &self,
        scope: SessionArtifactScope<'_>,
        after: Option<&str>,
        limit: u32,
    ) -> Result<Vec<SessionArtifactEvidence>, ArtifactReadError>;

    /// 只读取指定产物的稳定证据。宿主在文件读取前后分别调用此方法。
    fn read_artifact(
        &self,
        scope: SessionArtifactScope<'_>,
        artifact_id: &str,
    ) -> Result<SessionArtifactEvidence, ArtifactReadError>;
}
