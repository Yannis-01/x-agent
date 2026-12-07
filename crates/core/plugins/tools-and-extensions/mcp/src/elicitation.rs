//! 服务器向用户发起的问询。
//!
//! 服务器在执行工具时可以请用户补充信息。问询在这里登记并等待答复；HTTP 客户端
//! 通过 `mcp.elicitation.reply` 提交答复，答复按服务器和标识送回等待的一方。

use mcp_contracts::{ElicitationAction, McpElicitation, McpElicitationMode, McpError};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::oneshot;

/// 没有人答复时，问询等待的时间。
pub(crate) const ELICITATION_WAIT: Duration = Duration::from_secs(600);

/// 送给等待方的答复。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Reply {
    /// 同意，并带上填写的内容。
    Accept(serde_json::Value),
    /// 不提供内容。
    Decline,
    /// 取消操作。
    Cancel,
}

/// 一条等待答复的问询。
struct Pending {
    id: u64,
    server: String,
    elicitation_id: Option<String>,
    message: String,
    mode: McpElicitationMode,
    reply: Option<oneshot::Sender<Reply>>,
}

/// 全部等待答复的问询。
pub(crate) struct ElicitationRegistry {
    pending: Mutex<BTreeMap<u64, Pending>>,
    next_id: AtomicU64,
}

impl ElicitationRegistry {
    /// 创建空的登记表。
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            pending: Mutex::new(BTreeMap::new()),
            next_id: AtomicU64::new(1),
        })
    }

    fn allocate_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    /// 登记一条问询并等待答复。超过 `wait` 仍没有答复时按取消处理。
    pub async fn wait(
        &self,
        server: &str,
        message: &str,
        elicitation_id: Option<&str>,
        mode: McpElicitationMode,
        wait: Duration,
    ) -> Reply {
        let id = self.allocate_id();
        let (tx, rx) = oneshot::channel();
        let entry = Pending {
            id,
            server: server.to_owned(),
            elicitation_id: elicitation_id.map(str::to_owned),
            message: message.to_owned(),
            mode,
            reply: Some(tx),
        };
        {
            let mut pending = match self.pending.lock() {
                Ok(pending) => pending,
                Err(poisoned) => poisoned.into_inner(),
            };
            pending.insert(id, entry);
        }
        let reply = tokio::time::timeout(wait, rx).await;
        self.remove(id);
        match reply {
            Ok(Ok(reply)) => reply,
            Ok(Err(_cancelled)) => Reply::Cancel,
            Err(_elapsed) => Reply::Cancel,
        }
    }

    /// 当前等待答复的问询，按登记顺序排列。
    pub fn list(&self) -> Vec<McpElicitation> {
        self.locked().values().map(McpElicitation::from).collect()
    }

    /// 答复一条问询。给出 `elicitation_id` 时匹配标识，否则取这个服务器最早的一条。
    ///
    /// # Errors
    ///
    /// 这个服务器没有匹配的问询时返回 [`McpError::NotFound`]。
    pub fn reply(
        &self,
        server: &str,
        elicitation_id: Option<&str>,
        action: ElicitationAction,
        content: Option<serde_json::Value>,
    ) -> Result<(), McpError> {
        let mut pending = self.locked();
        let found = pending
            .values()
            .find(|item| {
                item.server == server
                    && elicitation_id.is_none_or(|id| item.elicitation_id.as_deref() == Some(id))
            })
            .map(|item| item.id);
        let Some(id) = found else {
            return Err(McpError::NotFound(format!(
                "no pending elicitation of MCP server {server}"
            )));
        };
        let Some(mut item) = pending.remove(&id) else {
            return Err(McpError::NotFound(format!(
                "no pending elicitation of MCP server {server}"
            )));
        };
        let answer = match action {
            ElicitationAction::Accept => Reply::Accept(content.unwrap_or(serde_json::Value::Null)),
            ElicitationAction::Decline => Reply::Decline,
            ElicitationAction::Cancel => Reply::Cancel,
        };
        if let Some(sender) = item.reply.take()
            && sender.send(answer).is_err()
        {
            tracing::debug!("the MCP elicitation waiter is no longer running");
        }
        Ok(())
    }

    /// 服务器断开后，它尚未答复的问询按取消处理。
    pub fn cancel_server(&self, server: &str) {
        let mut pending = self.locked();
        let ids: Vec<u64> = pending
            .values()
            .filter(|item| item.server == server)
            .map(|item| item.id)
            .collect();
        for id in ids {
            if let Some(mut item) = pending.remove(&id)
                && let Some(reply) = item.reply.take()
            {
                if reply.send(Reply::Cancel).is_err() {
                    tracing::debug!("the MCP elicitation waiter is no longer running");
                }
            }
        }
    }

    fn remove(&self, id: u64) {
        self.locked().remove(&id);
    }

    fn locked(&self) -> std::sync::MutexGuard<'_, BTreeMap<u64, Pending>> {
        match self.pending.lock() {
            Ok(pending) => pending,
            Err(poisoned) => poisoned.into_inner(),
        }
    }
}

impl From<&Pending> for McpElicitation {
    fn from(item: &Pending) -> Self {
        Self {
            server: item.server.clone(),
            elicitation_id: item.elicitation_id.clone(),
            message: item.message.clone(),
            mode: item.mode.clone(),
        }
    }
}

#[cfg(test)]
#[path = "../tests/unit/elicitation/tests.rs"]
mod tests;
