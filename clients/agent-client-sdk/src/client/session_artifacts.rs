//! 当前会话的只读托管产物目录与正文校验。

use super::{Client, session_path};
use crate::{ClientError, wire::is_lower_hex_digest};
use agent_contracts::SessionId;
use http::Method;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const PAGE_SIZE: usize = 50;
const MAX_ARTIFACT_BYTES: usize = 16 * 1024;

/// 只保存已知的公开字段。同版响应新增字段不会参与正文定位或再次输出。
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct SessionArtifactEntry {
    pub artifact_id: String,
    pub content_digest: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct SessionArtifactPage {
    pub artifacts: Vec<SessionArtifactEntry>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub next_after: Option<String>,
}

impl Client {
    /// 获取会话的产物标识和摘要。首页传入 `None`，续页传入上一页的末项 ID。
    pub async fn list_session_artifacts(
        &self,
        session: &SessionId,
        after: Option<&str>,
    ) -> Result<SessionArtifactPage, ClientError> {
        let mut path = artifact_catalog_path(session)?;
        if let Some(cursor) = after {
            if !is_lower_hex_digest(cursor) {
                return Err(ClientError::Protocol("invalid artifact page boundary"));
            }
            // 固定十六进制游标不含任何路径或查询分隔符。
            path.push_str("?after=");
            path.push_str(cursor);
        }
        let page: SessionArtifactPage = self.transport.json(Method::GET, &path, None).await?;
        if page.artifacts.len() > PAGE_SIZE {
            return Err(ClientError::Protocol("invalid artifact page size"));
        }
        let mut position = after.unwrap_or_default();
        for entry in &page.artifacts {
            let id = entry.artifact_id.as_str();
            if !is_lower_hex_digest(id)
                || !is_lower_hex_digest(&entry.content_digest)
                || id <= position
            {
                return Err(ClientError::Protocol("invalid artifact catalog entry"));
            }
            position = id;
        }
        // 只有满页可以承诺续页，且游标必须与最后一条记录对齐。
        if page
            .next_after
            .as_deref()
            .is_some_and(|next| page.artifacts.len() != PAGE_SIZE || next != position)
        {
            return Err(ClientError::Protocol(
                "invalid artifact catalog continuation",
            ));
        }
        Ok(page)
    }

    /// 读取目录条目对应的 UTF-8 正文。正文最多 16 KiB，返回前检查 SHA-256 摘要。
    pub async fn read_session_artifact(
        &self,
        session: &SessionId,
        entry: &SessionArtifactEntry,
    ) -> Result<String, ClientError> {
        if !is_lower_hex_digest(&entry.artifact_id) || !is_lower_hex_digest(&entry.content_digest) {
            return Err(ClientError::Protocol("invalid artifact catalog entry"));
        }
        let catalog = artifact_catalog_path(session)?;
        let path = format!("{catalog}/{}", entry.artifact_id);
        let filename = format!("{}.txt", entry.artifact_id);
        let bytes = self
            .transport
            .download_text_attachment(&path, &filename, MAX_ARTIFACT_BYTES)
            .await?;
        // 先校验目录中的原始字节摘要，确保换行和 BOM 等文本内容保持原样。
        if format!("{:x}", Sha256::digest(&bytes)) != entry.content_digest {
            return Err(ClientError::Protocol(
                "artifact checksum does not match its catalog entry",
            ));
        }
        String::from_utf8(bytes.to_vec())
            .map_err(|_| ClientError::Protocol("artifact is not valid UTF-8"))
    }
}

fn artifact_catalog_path(session: &SessionId) -> Result<String, ClientError> {
    if matches!(session.as_str(), "." | "..") {
        return Err(ClientError::Protocol("invalid Session ID"));
    }
    session_path(session, "/artifacts")
}
