//! 会话摘要分页只使用与原连接相同的回环服务。

use super::{Client, encode};
use crate::ClientError;
use http::Method;
use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize, Serialize)]
pub struct SessionCatalogEntry {
    pub session_id: String,
    pub workspace_id: String,
    #[serde(deserialize_with = "Option::deserialize")]
    pub title: Option<String>,
    pub state: String,
    pub state_version: i64,
    pub updated_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retention_until: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct SessionCatalogPage {
    pub sessions: Vec<SessionCatalogEntry>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub next_after: Option<String>,
}

impl Client {
    pub async fn list_sessions(
        &self,
        after: Option<&str>,
        limit: u32,
    ) -> Result<SessionCatalogPage, ClientError> {
        if !(1..=100).contains(&limit) || after.is_some_and(|after| !valid_id(after)) {
            return Err(ClientError::Protocol("invalid session page boundary"));
        }
        let mut path = format!("/api/v1/sessions?limit={limit}");
        if let Some(after) = after {
            path.push_str("&after=");
            path.push_str(&encode(after));
        }
        let page: SessionCatalogPage = self.transport.json(Method::GET, &path, None).await?;
        let mut position = after.unwrap_or_default();
        for session in &page.sessions {
            let id = session.session_id.as_str();
            // 校验续页单调推进，避免异常回执导致客户端重复遍历同一页。
            if !valid_id(id)
                || id <= position
                || session.state_version < 0
                || !matches!(
                    session.state.as_str(),
                    "Active" | "Idle" | "Archived" | "RecoveryError" | "Recovering"
                )
            {
                return Err(ClientError::Protocol("invalid session catalog entry"));
            }
            position = id;
        }
        let full = page.sessions.len() == limit as usize;
        if page.sessions.len() > limit as usize
            || page
                .next_after
                .as_deref()
                .is_some_and(|next| !full || next != position)
        {
            return Err(ClientError::Protocol(
                "invalid session catalog continuation",
            ));
        }
        Ok(page)
    }
}

fn valid_id(value: &str) -> bool {
    !value.trim().is_empty() && !value.chars().any(char::is_control)
}

#[cfg(test)]
#[path = "../../tests/unit/client/session_catalog/tests.rs"]
mod tests;
