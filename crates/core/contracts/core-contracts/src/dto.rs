//! Session、Turn、审批和恢复请求 DTO。

use super::{ApprovalId, IdempotencyKey, ModelRef, RequestId, SessionId, TurnId, WorkspaceId};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CreateSession {
    pub request_id: RequestId,
    pub idempotency_key: IdempotencyKey,
    pub workspace_id: WorkspaceId,
    pub title: String,
    pub config_profile: String,
}

impl CreateSession {
    /// 校验 Session 持久化前必须具备的字段。
    pub fn validate(&self) -> Result<(), ValidationError> {
        validate_request_and_idempotency(&self.request_id, &self.idempotency_key)?;
        if self.workspace_id.is_empty() {
            return Err(ValidationError::MissingWorkspaceId);
        }
        if self.title.trim().is_empty() {
            return Err(ValidationError::EmptyTitle);
        }
        if self.config_profile.trim().is_empty() {
            return Err(ValidationError::MissingConfigProfile);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SubmitTurn {
    pub request_id: RequestId,
    pub idempotency_key: IdempotencyKey,
    pub session_id: SessionId,
    pub input: String,
    pub client_capabilities: Vec<String>,
    pub model: Option<ModelRef>,
}

impl SubmitTurn {
    /// 创建不带可选客户端能力声明的 Turn 请求。
    pub fn new(
        request_id: RequestId,
        idempotency_key: IdempotencyKey,
        session_id: SessionId,
        input: String,
    ) -> Self {
        Self {
            request_id,
            idempotency_key,
            session_id,
            input,
            client_capabilities: Vec::new(),
            model: None,
        }
    }
    pub fn validate(&self) -> Result<(), ValidationError> {
        validate_request_and_idempotency(&self.request_id, &self.idempotency_key)?;
        if self.session_id.is_empty() {
            return Err(ValidationError::MissingSessionId);
        }
        if self.input.is_empty() {
            return Err(ValidationError::EmptyInput);
        }
        if let Some(model) = &self.model
            && [&model.provider_id, &model.model_id]
                .iter()
                .any(|id| id.trim().is_empty() || id.chars().any(char::is_control))
        {
            return Err(ValidationError::InvalidModelReference);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CancelTurn {
    pub request_id: RequestId,
    pub idempotency_key: IdempotencyKey,
    pub turn_id: TurnId,
    pub reason: String,
    pub state_version: i64,
}
impl CancelTurn {
    /// 在状态变更前校验带版本的取消命令。
    pub fn validate(&self) -> Result<(), ValidationError> {
        validate_request_and_idempotency(&self.request_id, &self.idempotency_key)?;
        if self.turn_id.is_empty() {
            return Err(ValidationError::MissingTurnId);
        }
        if self.reason.trim().is_empty() {
            return Err(ValidationError::EmptyReason);
        }
        validate_state_version(self.state_version)
    }
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ApprovalDecision {
    pub request_id: RequestId,
    pub idempotency_key: IdempotencyKey,
    pub approval_id: ApprovalId,
    pub decision: ApprovalDecisionKind,
    pub turn_state_version: i64,
}
impl ApprovalDecision {
    /// 根据 Turn 版本校验审批响应。
    pub fn validate(&self) -> Result<(), ValidationError> {
        validate_request_and_idempotency(&self.request_id, &self.idempotency_key)?;
        if self.approval_id.is_empty() {
            return Err(ValidationError::MissingApprovalId);
        }
        validate_state_version(self.turn_state_version)
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ApprovalDecisionKind {
    Approved,
    Denied,
    Cancelled,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResumeTurn {
    pub request_id: RequestId,
    pub idempotency_key: IdempotencyKey,
    pub turn_id: TurnId,
    pub state_version: i64,
}
impl ResumeTurn {
    /// 在重新进入执行循环前校验恢复命令。
    pub fn validate(&self) -> Result<(), ValidationError> {
        validate_request_and_idempotency(&self.request_id, &self.idempotency_key)?;
        if self.turn_id.is_empty() {
            return Err(ValidationError::MissingTurnId);
        }
        validate_state_version(self.state_version)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ValidationError {
    MissingRequestId,
    MissingIdempotencyKey,
    MissingSessionId,
    MissingWorkspaceId,
    MissingTurnId,
    MissingApprovalId,
    MissingConfigProfile,
    EmptyTitle,
    EmptyReason,
    InvalidStateVersion,
    EmptyInput,
    InvalidModelReference,
}

fn validate_request_and_idempotency(
    request_id: &RequestId,
    idempotency_key: &IdempotencyKey,
) -> Result<(), ValidationError> {
    if request_id.is_empty() {
        return Err(ValidationError::MissingRequestId);
    }
    if idempotency_key.is_empty() {
        return Err(ValidationError::MissingIdempotencyKey);
    }
    Ok(())
}

fn validate_state_version(version: i64) -> Result<(), ValidationError> {
    if version < 0 {
        Err(ValidationError::InvalidStateVersion)
    } else {
        Ok(())
    }
}
