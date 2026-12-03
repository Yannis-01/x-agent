//! 会话分支的公开 HTTP 契约和 Turn 接纳。

use super::{Client, session_path};
use crate::{ClientError, TurnReceipt};
use core_contracts::{EventId, SessionId, SubmitTurn};
use http::Method;
use serde::{Deserialize, Serialize, Serializer};
use serde_json::json;

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(transparent)]
pub struct BranchId(String);

impl BranchId {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    fn validate(&self) -> Result<(), ClientError> {
        if self.0.trim().is_empty() || self.0.contains(':') || self.0.chars().any(char::is_control)
        {
            return Err(ClientError::Protocol("invalid branch ID"));
        }
        Ok(())
    }
}

impl From<&str> for BranchId {
    fn from(value: &str) -> Self {
        Self(value.to_owned())
    }
}

impl From<String> for BranchId {
    fn from(value: String) -> Self {
        Self(value)
    }
}

/// 分支选择携带所属会话，提交前校验其与 Turn 的会话一致。
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct SessionBranch {
    #[serde(serialize_with = "serialize_session_id")]
    pub session_id: SessionId,
    pub branch_id: BranchId,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CreateBranch {
    pub branch_id: BranchId,
    pub parent_branch_id: Option<BranchId>,
    pub fork_event_id: Option<EventId>,
}

#[derive(Deserialize)]
struct BranchReceipt {
    session_id: String,
    branch_id: BranchId,
}

impl Client {
    /// 在指定会话中创建分支。精确重试沿用分支标识、父分支和分叉事件。
    pub async fn create_branch(
        &self,
        session: &SessionId,
        command: &CreateBranch,
    ) -> Result<SessionBranch, ClientError> {
        command.branch_id.validate()?;
        if let Some(parent) = &command.parent_branch_id {
            parent.validate()?;
        }
        let fork = command.fork_event_id.as_ref().map(EventId::as_str);
        if let Some(fork) = fork {
            if fork.trim().is_empty() || fork.chars().any(char::is_control) {
                return Err(ClientError::Protocol("invalid fork event ID"));
            }
            if fork != "genesis" && command.parent_branch_id.is_none() {
                return Err(ClientError::Protocol("fork event requires a parent branch"));
            }
        }
        let path = session_path(session, "/branches")?;
        let mut body = json!({"branch_id": command.branch_id});
        if let Some(parent) = &command.parent_branch_id {
            body["parent_branch_id"] = json!(parent);
        }
        if let Some(fork) = fork {
            body["fork_event_id"] = json!(fork);
        }
        let receipt: BranchReceipt = self.transport.json(Method::POST, &path, Some(body)).await?;
        if receipt.session_id != session.as_str() || receipt.branch_id != command.branch_id {
            return Err(ClientError::Protocol(
                "branch receipt does not match the command",
            ));
        }
        Ok(SessionBranch {
            session_id: session.clone(),
            branch_id: receipt.branch_id,
        })
    }

    /// 提交到服务端选择的默认分支。重试保留请求 ID 和幂等键。
    pub async fn submit_turn(&self, input: &SubmitTurn) -> Result<TurnReceipt, ClientError> {
        self.submit_turn_with_branch(input, None).await
    }

    /// 提交到指定分支。重试保留原分支、请求 ID 和幂等键。
    pub async fn submit_turn_in_branch(
        &self,
        input: &SubmitTurn,
        branch: &SessionBranch,
    ) -> Result<TurnReceipt, ClientError> {
        if input.session_id != branch.session_id {
            return Err(ClientError::Protocol("branch belongs to another session"));
        }
        branch.branch_id.validate()?;
        self.submit_turn_with_branch(input, Some(&branch.branch_id))
            .await
    }

    async fn submit_turn_with_branch(
        &self,
        input: &SubmitTurn,
        branch: Option<&BranchId>,
    ) -> Result<TurnReceipt, ClientError> {
        input.validate().map_err(ClientError::InvalidCommand)?;
        let path = session_path(&input.session_id, "/turns")?;
        let mut body = json!({
            "request_id": input.request_id.as_str(),
            "idempotency_key": input.idempotency_key.as_str(),
            "input": input.input,
            "client_capabilities": input.client_capabilities,
        });
        // 默认分支继续使用原请求形状，兼容只识别旧字段的服务端。
        if let Some(branch) = branch {
            body["branch_id"] = json!(branch);
        }
        if let Some(model) = &input.model {
            body["model"] = json!(model);
        }
        self.transport.json(Method::POST, &path, Some(body)).await
    }
}

fn serialize_session_id<S: Serializer>(id: &SessionId, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(id.as_str())
}
