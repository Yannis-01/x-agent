//! 审批命令的错误状态统一在 HTTP 边界转换。

use super::{
    ApprovalInputError, ErrorResponse, GatewayError, gateway_error_response, validation_response,
};
use authorization_and_approval_contracts::RuntimeApprovalStoreError;
use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use codeagent_plugin_session_management::storage::StorageError;

pub(super) enum ApprovalError {
    Input(ApprovalInputError),
    Validation(&'static str, Option<String>),
    Launcher(StatusCode, &'static str),
    Gateway(GatewayError),
    Conflict,
    SessionRecoveryRequired,
    WriteContention,
    OutcomeUnknown,
    NotFound,
    Unavailable,
}

impl From<ApprovalInputError> for ApprovalError {
    fn from(error: ApprovalInputError) -> Self {
        Self::Input(error)
    }
}

impl From<GatewayError> for ApprovalError {
    fn from(error: GatewayError) -> Self {
        Self::Gateway(error)
    }
}

impl From<StorageError> for ApprovalError {
    fn from(error: StorageError) -> Self {
        match error {
            StorageError::NotFound(_) => Self::NotFound,
            StorageError::TurnConflict | StorageError::DuplicateIdempotency => Self::Conflict,
            StorageError::SessionRecoveryRequired => Self::SessionRecoveryRequired,
            StorageError::WriteContention => Self::WriteContention,
            _ => Self::Unavailable,
        }
    }
}

impl From<RuntimeApprovalStoreError> for ApprovalError {
    fn from(error: RuntimeApprovalStoreError) -> Self {
        match error {
            RuntimeApprovalStoreError::NotFound => Self::NotFound,
            RuntimeApprovalStoreError::StateConflict
            | RuntimeApprovalStoreError::IdempotencyConflict => Self::Conflict,
            RuntimeApprovalStoreError::SessionRecoveryRequired => Self::SessionRecoveryRequired,
            RuntimeApprovalStoreError::WriteContention => Self::WriteContention,
            RuntimeApprovalStoreError::OutcomeUnknown => Self::OutcomeUnknown,
            RuntimeApprovalStoreError::Unavailable => Self::Unavailable,
        }
    }
}

impl ApprovalError {
    /// 已尝试提交时，持久层未证明争用可安全重试的错误都不建议重放。
    pub(super) fn write_outcome(error: StorageError) -> Self {
        match Self::from(error) {
            Self::Unavailable => Self::OutcomeUnknown,
            known => known,
        }
    }
}

impl IntoResponse for ApprovalError {
    fn into_response(self) -> Response {
        let (status, body) = match self {
            Self::Input(error) => return error.into_response(),
            Self::Validation(detail, request_id) => {
                return validation_response(detail, request_id.as_deref());
            }
            Self::Gateway(error) => return gateway_error_response(error),
            Self::Launcher(status, detail) => (
                status,
                ErrorResponse::new("permission_denied", detail, false),
            ),
            Self::NotFound => (
                StatusCode::NOT_FOUND,
                ErrorResponse::new("not_found", "approval not found", false),
            ),
            Self::Conflict => (
                StatusCode::CONFLICT,
                ErrorResponse::new(
                    "conflict",
                    "approval binding, version, or decision changed",
                    false,
                ),
            ),
            Self::SessionRecoveryRequired => (
                StatusCode::CONFLICT,
                ErrorResponse::new(
                    "session_recovery_required",
                    "Session requires operator recovery",
                    false,
                ),
            ),
            Self::WriteContention => (
                StatusCode::CONFLICT,
                ErrorResponse::new("conflict", "approval write lock is busy", true),
            ),
            Self::OutcomeUnknown => (
                StatusCode::SERVICE_UNAVAILABLE,
                ErrorResponse::new(
                    "unavailable",
                    "approval write outcome is unavailable",
                    false,
                ),
            ),
            Self::Unavailable => (
                StatusCode::SERVICE_UNAVAILABLE,
                ErrorResponse::new("unavailable", "approval persistence is unavailable", true),
            ),
        };
        (status, Json(body.with_status(status))).into_response()
    }
}
