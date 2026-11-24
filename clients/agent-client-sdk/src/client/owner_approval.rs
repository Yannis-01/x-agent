//! 使用当前会话的所有者凭据读取并响应经过绑定的运行时审批。

use super::{Client, session_path};
use crate::{
    ApprovalReceipt, ClientError,
    approval_operator::{respond_runtime, runtime_id},
    transport::REQUEST_TIMEOUT,
    wire::is_lower_hex_digest,
};
use agent_contracts::{ApprovalDecision, SessionId};
use http::{Method, StatusCode};
use serde::Deserialize;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub struct PendingApproval {
    pub approval_id: String,
    pub session_id: String,
    pub turn_id: String,
    pub turn_state_version: i64,
    pub expires_at: u64,
    pub plugin_id: String,
    pub plugin_version: String,
    pub capability: String,
    pub action: String,
    pub risk: String,
    pub permissions: Vec<String>,
    pub parameter_digest: String,
}

impl Client {
    pub async fn pending_approval(
        &self,
        session: &SessionId,
    ) -> Result<Option<PendingApproval>, ClientError> {
        if matches!(session.as_str(), "." | "..") {
            return Err(ClientError::Protocol("invalid Session ID"));
        }
        let detail: Option<PendingApproval> = self
            .transport
            .json_with_status(
                Method::GET,
                &session_path(session, "/approval")?,
                None,
                REQUEST_TIMEOUT,
                Some(StatusCode::OK),
            )
            .await?;
        if let Some(detail) = &detail {
            detail.validate()?;
            if detail.session_id != session.as_str() {
                return Err(ClientError::Protocol(
                    "approval belongs to a different Session",
                ));
            }
        }
        Ok(detail)
    }

    /// 只提交已展示审批的标识和 Turn 版本。相同输入可读取服务端的幂等回执。
    pub async fn respond_pending_approval(
        &self,
        detail: &PendingApproval,
        command: &ApprovalDecision,
    ) -> Result<ApprovalReceipt, ClientError> {
        detail.validate()?;
        if command.approval_id.as_str() != detail.approval_id
            || command.turn_state_version != detail.turn_state_version
        {
            return Err(ClientError::Protocol(
                "approval decision does not match the pending approval",
            ));
        }
        respond_runtime(&self.transport, command, Some(StatusCode::ACCEPTED)).await
    }
}

impl PendingApproval {
    fn validate(&self) -> Result<(), ClientError> {
        runtime_id(&self.approval_id)?;
        let visible =
            |value: &str| !value.trim().is_empty() && !value.chars().any(char::is_control);
        if self.turn_state_version < 0
            || self.expires_at == 0
            || !is_lower_hex_digest(&self.parameter_digest)
            || [
                &self.session_id,
                &self.turn_id,
                &self.plugin_id,
                &self.plugin_version,
                &self.capability,
                &self.action,
                &self.risk,
            ]
            .into_iter()
            .chain(&self.permissions)
            .any(|value| !visible(value))
        {
            return Err(ClientError::Protocol("invalid pending approval binding"));
        }
        Ok(())
    }
}
