//! 应用层产物边界委派到与附件相同的操作系统身份校验。

use agent_storage_sqlite::{ArtifactDirectory, ArtifactPublicationError};
use sha2::{Digest, Sha256};
use std::{io, path::Path, sync::Arc};

pub(crate) const MAX_ARTIFACT_BYTES: usize = 16 * 1024;

#[derive(Clone)]
pub(super) struct ArtifactFiles(Arc<ArtifactDirectory>);

impl ArtifactFiles {
    pub(super) fn open(data: &Path) -> io::Result<Self> {
        Ok(Self(Arc::new(ArtifactDirectory::open(data)?)))
    }

    /// 对账只能打开已存在的受控目录。关闭派发时不创建新的产物目录。
    pub(super) fn open_existing(data: &Path) -> io::Result<Self> {
        Ok(Self(Arc::new(ArtifactDirectory::open_existing(data)?)))
    }

    pub(super) fn save<T>(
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
        self.0.save_with_permit(id, content, before_publish)
    }

    pub(super) fn matches(&self, id: &str, digest: &str) -> io::Result<bool> {
        self.0.matches(id, digest, MAX_ARTIFACT_BYTES)
    }
}

pub(super) fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[cfg(test)]
#[path = "../../tests/unit/side_effects/files/tests.rs"]
mod tests;
