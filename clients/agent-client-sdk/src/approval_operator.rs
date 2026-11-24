//! 显式本机审批客户端，仅提供运行时审批命令。

use crate::{
    ApprovalReceipt, ClientError,
    transport::{LoopbackTransport, REQUEST_TIMEOUT},
};
use agent_contracts::{
    ApprovalDecision, ApprovalDecisionKind, ApprovalId, IdempotencyKey, RequestId,
};
use http::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::net::SocketAddr;

mod candidates;
pub use candidates::{ApprovalRenewalCandidate, ApprovalRenewalPage};

pub struct ApprovalOperator(LoopbackTransport);

#[derive(Debug, Deserialize, Serialize)]
pub struct ApprovalRenewalReceipt {
    pub approval_id: String,
    pub turn_id: String,
    pub turn_state_version: i64,
}

impl ApprovalOperator {
    /// 不读取普通设备凭据或启动器管理员令牌。
    pub fn from_system_credentials(address: SocketAddr) -> Result<Self, ClientError> {
        let token = agent_local_credentials::approval_token(address)
            .map_err(|_| ClientError::Protocol("approval credential storage is unavailable"))?
            .ok_or(ClientError::Protocol(
                "a current managed approval credential is required",
            ))?;
        Self::from_token(address, token.as_str())
    }

    pub fn from_token(address: SocketAddr, token: &str) -> Result<Self, ClientError> {
        LoopbackTransport::new(address, Some(token)).map(Self)
    }

    pub async fn respond(&self, input: &ApprovalDecision) -> Result<ApprovalReceipt, ClientError> {
        respond_runtime(&self.0, input, None).await
    }

    pub async fn renew(
        &self,
        approval: &ApprovalId,
        request: &RequestId,
        key: &IdempotencyKey,
        state_version: i64,
    ) -> Result<ApprovalRenewalReceipt, ClientError> {
        let id = runtime_id(approval.as_str())?;
        if request.as_str().trim().is_empty() || key.as_str().trim().is_empty() || state_version < 0
        {
            return Err(ClientError::Protocol("invalid approval renewal command"));
        }
        let receipt: ApprovalRenewalReceipt = self
            .0
            .json(
                Method::POST,
                &format!("/api/v1/approvals/{id}/renew"),
                Some(json!({
                    "request_id": request.as_str(),
                    "idempotency_key": key.as_str(),
                    "turn_state_version": state_version,
                })),
            )
            .await?;
        if runtime_id(&receipt.approval_id)? == id
            || receipt.turn_id.is_empty()
            || receipt.turn_state_version <= state_version
        {
            return Err(ClientError::Protocol("invalid approval renewal receipt"));
        }
        Ok(receipt)
    }
}

pub(crate) async fn respond_runtime(
    transport: &LoopbackTransport,
    input: &ApprovalDecision,
    status: Option<StatusCode>,
) -> Result<ApprovalReceipt, ClientError> {
    let payload = runtime_decision_payload(input)?;
    let id = input.approval_id.as_str();
    let receipt: ApprovalReceipt = transport
        .json_with_status(
            Method::POST,
            &format!("/api/v1/approvals/{id}/respond"),
            Some(payload),
            REQUEST_TIMEOUT,
            status,
        )
        .await?;
    validate_runtime_receipt(receipt, id)
}

pub(crate) fn runtime_decision_payload(
    input: &ApprovalDecision,
) -> Result<serde_json::Value, ClientError> {
    input.validate().map_err(ClientError::InvalidCommand)?;
    let id = runtime_id(input.approval_id.as_str())?;
    let decision = match input.decision {
        ApprovalDecisionKind::Approved => "approved",
        ApprovalDecisionKind::Denied => "denied",
        ApprovalDecisionKind::Cancelled => "cancelled",
    };
    Ok(json!({
        "approval_id": id,
        "request_id": input.request_id.as_str(),
        "idempotency_key": input.idempotency_key.as_str(),
        "turn_state_version": input.turn_state_version,
        "decision": decision,
    }))
}

pub(crate) fn validate_runtime_receipt(
    receipt: ApprovalReceipt,
    id: &str,
) -> Result<ApprovalReceipt, ClientError> {
    if receipt.approval_id != id || receipt.state != "resolved" {
        return Err(ClientError::Protocol("invalid approval response receipt"));
    }
    Ok(receipt)
}

pub(crate) fn runtime_id(id: &str) -> Result<&str, ClientError> {
    if id.strip_prefix("approval-turn-").is_some_and(|suffix| {
        suffix.len() == 32
            && suffix
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    }) {
        Ok(id)
    } else {
        Err(ClientError::Protocol(
            "expected a runtime approval identifier",
        ))
    }
}
