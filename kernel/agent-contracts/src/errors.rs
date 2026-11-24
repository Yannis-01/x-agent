//! Turn 状态、错误分类和统一错误对象。

use super::RequestId;
use std::collections::BTreeMap;
use std::time::Duration;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TurnState {
    Created,
    Admitted,
    Running,
    WaitingApproval,
    Committing,
    Completed,
    Failed,
    Cancelled,
    Suspended,
    Recovering,
    Reconcile,
}

impl TurnState {
    /// 稳定持久化名称供各可信存储实现使用。
    pub const fn as_persisted_name(self) -> &'static str {
        match self {
            Self::Created => "Created",
            Self::Admitted => "Admitted",
            Self::Running => "Running",
            Self::WaitingApproval => "WaitingApproval",
            Self::Committing => "Committing",
            Self::Suspended => "Suspended",
            Self::Recovering => "Recovering",
            Self::Reconcile => "Reconcile",
            Self::Completed => "Completed",
            Self::Cancelled => "Cancelled",
            Self::Failed => "Failed",
        }
    }

    pub fn from_persisted_name(value: &str) -> Option<Self> {
        match value {
            "Created" => Some(Self::Created),
            "Admitted" => Some(Self::Admitted),
            "Running" => Some(Self::Running),
            "WaitingApproval" => Some(Self::WaitingApproval),
            "Committing" => Some(Self::Committing),
            "Suspended" => Some(Self::Suspended),
            "Recovering" => Some(Self::Recovering),
            "Reconcile" => Some(Self::Reconcile),
            "Completed" => Some(Self::Completed),
            "Cancelled" => Some(Self::Cancelled),
            "Failed" => Some(Self::Failed),
            _ => None,
        }
    }

    /// 终态 Turn 不能再接收工作或继续迁移状态。
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }
    pub fn can_recover(self) -> bool {
        matches!(self, Self::Suspended | Self::Reconcile | Self::Failed)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ErrorCategory {
    Validation,
    PermissionDenied,
    ApprovalRequired,
    Timeout,
    Cancelled,
    Unavailable,
    NotFound,
    RateLimited,
    QueueFull,
    ResourceExhausted,
    Conflict,
    VersionIncompatible,
    StateMigrationFailed,
    SideEffectUnknown,
    Internal,
}

impl ErrorCategory {
    /// 返回协议适配器使用的默认 HTTP 状态映射。
    pub fn default_status(self) -> u16 {
        match self {
            Self::Validation => 400,
            Self::NotFound => 404,
            Self::PermissionDenied => 403,
            Self::ApprovalRequired => 202,
            Self::Conflict | Self::VersionIncompatible | Self::SideEffectUnknown => 409,
            Self::QueueFull | Self::RateLimited | Self::ResourceExhausted => 429,
            Self::Unavailable | Self::StateMigrationFailed => 503,
            Self::Timeout => 504,
            Self::Cancelled => 499,
            Self::Internal => 500,
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            Self::Validation => "validation",
            Self::PermissionDenied => "permission_denied",
            Self::ApprovalRequired => "approval_required",
            Self::Timeout => "timeout",
            Self::Cancelled => "cancelled",
            Self::Unavailable => "unavailable",
            Self::NotFound => "not_found",
            Self::RateLimited => "rate_limited",
            Self::QueueFull => "queue_full",
            Self::ResourceExhausted => "resource_exhausted",
            Self::Conflict => "conflict",
            Self::VersionIncompatible => "version_incompatible",
            Self::StateMigrationFailed => "state_migration_failed",
            Self::SideEffectUnknown => "side_effect_unknown",
            Self::Internal => "internal",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ErrorObject {
    pub category: ErrorCategory,
    pub status: u16,
    pub code: String,
    pub title: String,
    pub detail: String,
    pub request_id: RequestId,
    pub retryable: bool,
    pub retry_after: Option<Duration>,
    pub details: BTreeMap<String, String>,
}

impl ErrorObject {
    /// 创建与传输协议无关、包含重试元数据的错误对象。
    pub fn new(
        category: ErrorCategory,
        status: u16,
        code: impl Into<String>,
        detail: impl Into<String>,
        request_id: RequestId,
    ) -> Self {
        Self {
            category,
            status,
            code: code.into(),
            title: category.code().to_owned(),
            detail: detail.into(),
            request_id,
            retryable: matches!(
                category,
                ErrorCategory::Unavailable
                    | ErrorCategory::Timeout
                    | ErrorCategory::RateLimited
                    | ErrorCategory::QueueFull
                    | ErrorCategory::Conflict
            ),
            retry_after: None,
            details: BTreeMap::new(),
        }
    }
    pub fn retry_after(mut self, duration: Duration) -> Self {
        self.retry_after = Some(duration);
        self
    }
    pub fn with_details(mut self, details: BTreeMap<String, String>) -> Self {
        self.details = details;
        self
    }
}
