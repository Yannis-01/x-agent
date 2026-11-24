//! 本机 Session 摘要查询的可信持久化端口。

use serde::Serialize;
use std::fmt;

#[derive(Serialize)]
pub struct SessionCatalogEntry {
    pub session_id: String,
    pub workspace_id: String,
    pub title: Option<String>,
    pub state: String,
    pub state_version: i64,
    pub updated_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retention_until: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionCatalogError;

impl fmt::Display for SessionCatalogError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("session catalog unavailable")
    }
}

impl std::error::Error for SessionCatalogError {}

/// 仅返回指定主体可见的会话摘要，按会话标识的二进制顺序严格向后翻页。
pub trait SessionCatalogReader: Send + Sync {
    fn read_session_catalog(
        &self,
        owner: &str,
        after: Option<&str>,
        limit: u32,
    ) -> Result<Vec<SessionCatalogEntry>, SessionCatalogError>;
}
