//! 服务器向用户发起的问询。
//!
//! 服务器在执行工具时可以请用户补充信息。问询在这里登记并等待答复；HTTP 客户端
//! 通过 `mcp.elicitation.reply` 提交答复，答复按服务器和标识送回等待的一方。
//!
//! 问询的前后各有一个供声明式 Hook 使用的挂点。交给用户之前先经过
//! `mcp.elicitation`：有监听方给出决定时直接用它答复服务器，不再打扰用户。用户的
//! 答复送回服务器之前经过 `mcp.elicitation_result`，监听方可以改写它。没有监听方
//! 时，行为与不接 Hook 时相同。

use cordis_plugin_sdk::Context;
use core_contracts::SessionId;
use mcp_contracts::{
    ElicitationAction, ElicitationArgs, ElicitationDecision, ElicitationMode,
    ElicitationResultArgs, ElicitationResultWaterfall, ElicitationWaterfall, McpElicitation,
    McpElicitationMode, McpError,
};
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

/// 每台服务器上正在执行的工具调用所属的会话。
///
/// 连接是整个进程共用的，服务器发起问询时不带会话。MCP 客户端用这张表找出这台
/// 服务器当前为之服务的会话：同一时刻有多个会话在调用时，取最近开始的那一个。
#[derive(Default)]
pub(crate) struct InFlightSessions {
    sessions: Mutex<BTreeMap<String, Vec<SessionId>>>,
}

impl InFlightSessions {
    /// 记录 `server` 上开始了一次属于 `session` 的调用；返回的守卫释放时结束记录。
    pub fn enter(self: &Arc<Self>, server: &str, session: SessionId) -> InFlightGuard {
        if !session.is_empty()
            && let Ok(mut sessions) = self.sessions.lock()
        {
            sessions.entry(server.to_owned()).or_default().push(session);
        }
        InFlightGuard {
            sessions: Arc::clone(self),
            server: server.to_owned(),
        }
    }

    /// `server` 上最近一次调用所属的会话；没有调用在进行时为空。
    fn current(&self, server: &str) -> SessionId {
        let sessions = match self.sessions.lock() {
            Ok(sessions) => sessions,
            Err(poisoned) => poisoned.into_inner(),
        };
        sessions
            .get(server)
            .and_then(|sessions| sessions.last())
            .cloned()
            .unwrap_or_default()
    }

    fn leave(&self, server: &str) {
        if let Ok(mut sessions) = self.sessions.lock()
            && let Some(entries) = sessions.get_mut(server)
        {
            entries.pop();
            if entries.is_empty() {
                sessions.remove(server);
            }
        }
    }
}

/// [`InFlightSessions::enter`] 返回的守卫，释放时结束对应的记录。
pub(crate) struct InFlightGuard {
    sessions: Arc<InFlightSessions>,
    server: String,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.sessions.leave(&self.server);
    }
}

/// 全部等待答复的问询。
pub(crate) struct ElicitationRegistry {
    pending: Mutex<BTreeMap<u64, Pending>>,
    next_id: AtomicU64,
    /// 发起两个 Hook 挂点时使用的上下文。
    hooks: Context,
    /// 各台服务器上正在执行的工具调用所属的会话。
    sessions: Arc<InFlightSessions>,
}

impl ElicitationRegistry {
    /// 创建空的登记表。`hooks` 用来发起 `mcp.elicitation` 和
    /// `mcp.elicitation_result` 两个挂点。
    pub fn new(hooks: Context, sessions: Arc<InFlightSessions>) -> Arc<Self> {
        Arc::new(Self {
            pending: Mutex::new(BTreeMap::new()),
            next_id: AtomicU64::new(1),
            hooks,
            sessions,
        })
    }

    /// 每台服务器上正在执行的工具调用所属的会话。
    pub fn sessions(&self) -> Arc<InFlightSessions> {
        Arc::clone(&self.sessions)
    }

    fn allocate_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    /// 发起一条问询并取得最终送回服务器的答复。
    ///
    /// 请求先经过 `mcp.elicitation`，有决定时直接采用。否则登记并等待用户，超过
    /// `wait` 仍没有答复时按取消处理；用户的答复再经过 `mcp.elicitation_result`。
    pub async fn request(
        &self,
        server: &str,
        message: &str,
        elicitation_id: Option<&str>,
        mode: McpElicitationMode,
        wait: Duration,
    ) -> Reply {
        let session_id = self.sessions.current(server);
        let (kind, url, requested_schema) = match &mode {
            McpElicitationMode::Form { requested_schema } => (
                Some(ElicitationMode::Form),
                None,
                Some(requested_schema.clone()),
            ),
            McpElicitationMode::Url { url } => {
                (Some(ElicitationMode::Url), Some(url.clone()), None)
            }
        };
        let request = ElicitationArgs {
            session_id: session_id.clone(),
            mcp_server_name: server.to_owned(),
            elicitation_id: elicitation_id.map(str::to_owned),
            requested_schema,
            message: message.to_owned(),
            url,
            mode: kind,
        };
        if let Some(decision) = decide(&self.hooks, request).await {
            return reply_of(decision);
        }

        let user = self.wait(server, message, elicitation_id, mode, wait).await;
        let (action, content) = match user {
            Reply::Accept(content) => (ElicitationAction::Accept, Some(content)),
            Reply::Decline => (ElicitationAction::Decline, None),
            Reply::Cancel => (ElicitationAction::Cancel, None),
        };
        let result = ElicitationResultArgs {
            session_id,
            mcp_server_name: server.to_owned(),
            elicitation_id: elicitation_id.map(str::to_owned),
            action,
            content: content.clone(),
            mode: kind,
        };
        let decision = override_result(&self.hooks, result).await;
        // 监听方没有给出填写内容时，沿用用户填写的内容。
        let content = decision.content.or(content);
        reply_of(ElicitationDecision {
            action: decision.action,
            content,
        })
    }

    /// 登记一条问询并等待答复。超过 `wait` 仍没有答复时按取消处理。
    async fn wait(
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
                && reply.send(Reply::Cancel).is_err()
            {
                tracing::debug!("the MCP elicitation waiter is no longer running");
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

/// 请求交给用户之前经过 `mcp.elicitation`。没有监听方作出决定，或者挂点无法运行
/// 时返回空，问询照常交给用户。
async fn decide(hooks: &Context, request: ElicitationArgs) -> Option<ElicitationDecision> {
    let outcome = hooks
        .waterfall::<ElicitationWaterfall, _, _>(request, |_| async { Ok(None) })
        .await;
    match outcome {
        Ok(decision) => decision,
        Err(error) => {
            tracing::warn!(%error, "the mcp.elicitation hook point cannot be run");
            None
        }
    }
}

/// 用户的答复送回服务器之前经过 `mcp.elicitation_result`。没有监听方，或者挂点
/// 无法运行时，返回用户的原始答复。
async fn override_result(hooks: &Context, result: ElicitationResultArgs) -> ElicitationDecision {
    let fallback = ElicitationDecision {
        action: result.action,
        content: result.content.clone(),
    };
    let outcome = hooks
        .waterfall::<ElicitationResultWaterfall, _, _>(result, |result| async move {
            Ok(ElicitationDecision {
                action: result.action,
                content: result.content,
            })
        })
        .await;
    outcome.unwrap_or_else(|error| {
        tracing::warn!(%error, "the mcp.elicitation_result hook point cannot be run");
        fallback
    })
}

/// 把一个决定转换成送给服务器的答复。
fn reply_of(decision: ElicitationDecision) -> Reply {
    match decision.action {
        ElicitationAction::Accept => {
            Reply::Accept(decision.content.unwrap_or(serde_json::Value::Null))
        }
        ElicitationAction::Decline => Reply::Decline,
        ElicitationAction::Cancel => Reply::Cancel,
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
