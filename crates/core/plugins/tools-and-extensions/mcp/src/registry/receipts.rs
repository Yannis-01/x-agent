//! Opt-in MCP extension for a previously dispatched operation. Recovery never
//! accepts tool arguments and never calls tools/call.
use super::{Command, Connected, Registry};
use mcp_contracts::{McpError, McpServerEntry};
use rmcp::model::{ClientRequest, CustomRequest, RequestMetaObject, ServerResult};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::{Arc, Weak};
use tool_execution_contracts::ToolExecution;

const CAP: &str = "codeagent/receipts";

tokio::task_local! {
    pub(super) static CURRENT: Invocation;
}

// Only the tool executor supplies this identity. Direct calls and hooks have no
// authority to mint recoverable operations.
pub(super) struct Invocation {
    pub session: String,
    pub run: String,
    pub call: String,
}

pub(crate) async fn for_execution<T>(
    execution: &ToolExecution,
    f: impl std::future::Future<Output = T>,
) -> T {
    let p = execution.prepared();
    let req = p.context().request();
    let Some(sid) = &req.session_id else {
        return f.await;
    };
    CURRENT
        .scope(
            Invocation {
                session: sid.to_string(),
                run: req.request_id.to_string(),
                call: p.call().call_id.to_string(),
            },
            f,
        )
        .await
}

/// Negotiated identity of the live connection and the enabled tool.
pub struct Provider<'a> {
    pub entry: &'a McpServerEntry,
    pub authority: String,
    pub tool: String,
    pub schema: Value,
    pub idempotent: bool,
}

fn provider<'a>(c: &'a Connected, tool: &str) -> Option<Provider<'a>> {
    let handshake = c.linked.connection.peer.peer_info()?;
    let ext = handshake.capabilities.experimental.as_ref()?.get(CAP)?;
    if ext.get("version")?.as_u64()? != 1 {
        return None;
    }
    let authority = ext.get("authority")?.as_str()?;
    let cap = ext.get("tools")?.as_object()?.get(tool)?.as_object()?;
    let info = c.tools().into_iter().find(|t| t.name == tool)?;
    Some(Provider {
        entry: &c.entry,
        authority: authority.into(),
        tool: tool.into(),
        schema: info.input_schema,
        idempotent: cap.get("idempotent").and_then(Value::as_bool) == Some(true),
    })
}

/// Host-controlled proof, separate from the model-supplied arguments.
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Operation {
    pub key: String,
    pub digest: String,
    pub authority: String,
    pub tool: String,
}

pub trait ReceiptJournal: Send + Sync {
    fn attach(&self, client: ReceiptClient);
    fn prepare(
        &self,
        session: &str,
        run: &str,
        call: &str,
        provider: &Provider<'_>,
        arguments: &Value,
    ) -> Result<Option<Operation>, McpError>;
}

pub(super) fn metadata(
    journal: &dyn ReceiptJournal,
    c: &Connected,
    tool: &str,
    arguments: &Value,
) -> Result<Option<RequestMetaObject>, McpError> {
    let Some(provider) = provider(c, tool) else {
        return Ok(None);
    };
    let op = CURRENT
        .try_with(|i| journal.prepare(&i.session, &i.run, &i.call, &provider, arguments))
        .unwrap_or(Ok(None))?;
    Ok(op.map(|op| {
        let mut meta = RequestMetaObject::new();
        meta.insert(CAP.into(), serde_json::json!(op));
        meta
    }))
}

/// A weak reference avoids retaining a retired MCP registry through the journal.
#[derive(Clone)]
pub struct ReceiptClient(pub(super) Weak<Registry>);
pub struct Channel {
    peer: Arc<Connected>,
    tool: String,
}

impl ReceiptClient {
    /// Use a live tool registration. Never initiate a connection for recovery.
    pub async fn open(&self, server: &str, tool: &str) -> Option<Channel> {
        let registry = self.0.upgrade()?;
        let peer = registry
            .request(|reply| Command::CallTool {
                server: server.into(),
                tool: tool.into(),
                reply,
            })
            .await
            .ok()?;
        Some(Channel {
            peer,
            tool: tool.into(),
        })
    }
}

#[derive(PartialEq, Eq, Debug)]
pub enum Outcome {
    Completed(String),
    NotExecuted,
    Unknown,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    key: String,
    digest: String,
    authority: String,
    tool: String,
    state: String,
    #[serde(default)]
    output: Option<String>,
}

fn decode(op: &Operation, value: Value) -> Outcome {
    let Ok(reply) = serde_json::from_value::<Reply>(value) else {
        return Outcome::Unknown;
    };
    if reply.key != op.key
        || reply.digest != op.digest
        || reply.authority != op.authority
        || reply.tool != op.tool
    {
        return Outcome::Unknown;
    }
    match (reply.state.as_str(), reply.output) {
        ("completed", Some(out)) if out.len() <= 65536 => Outcome::Completed(out),
        ("not_executed", None) => Outcome::NotExecuted,
        _ => Outcome::Unknown,
    }
}

impl Channel {
    pub fn provider(&self) -> Option<Provider<'_>> {
        provider(&self.peer, &self.tool)
    }
    pub async fn lookup(&self, op: &Operation) -> Outcome {
        self.send(op, "codeagent/receipts/lookup").await
    }
    /// Retry refers only to the server's durable reservation of this exact key.
    pub async fn retry_reserved(&self, op: &Operation) -> Outcome {
        if !self.provider().is_some_and(|p| p.idempotent) {
            return Outcome::Unknown;
        }
        self.send(op, "codeagent/receipts/retry").await
    }
    async fn send(&self, op: &Operation, method: &str) -> Outcome {
        if !self
            .provider()
            .is_some_and(|p| p.tool == op.tool && p.authority == op.authority)
        {
            return Outcome::Unknown;
        }
        let request =
            ClientRequest::CustomRequest(CustomRequest::new(method, Some(serde_json::json!(op))));
        match self.peer.linked.connection.peer.send_request(request).await {
            Ok(ServerResult::CustomResult(result)) => decode(op, result.0),
            _ => Outcome::Unknown,
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/registry/receipts.rs"]
mod tests;
