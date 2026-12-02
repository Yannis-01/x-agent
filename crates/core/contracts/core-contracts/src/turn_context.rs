//! 执行前读取持久对话及固定的 Provider 装配。

use crate::{SessionId, SubjectId, TurnId, WorkspaceId, model::ModelRef};
use std::{error::Error, fmt};

#[derive(Clone, Copy)]
pub struct TurnContextRequest<'a> {
    pub turn_id: &'a TurnId,
    pub session_id: Option<&'a SessionId>,
    pub subject_id: &'a SubjectId,
    pub workspace_id: Option<&'a WorkspaceId>,
    pub expected_state_version: Option<i64>,
    pub max_context_bytes: usize,
}

impl TurnContextRequest<'_> {
    /// 缺失的 Session 不允许读取。未显式指定的工作区由持久绑定确定。
    pub fn matches_scope(&self, session: &str, owner: &str, workspace: &str) -> bool {
        self.session_id.is_some_and(|id| id.as_str() == session)
            && self.subject_id.as_str() == owner
            && self.workspace_id.is_none_or(|id| id.as_str() == workspace)
    }
}

/// 同一读视图中的当前输入、前序完整文本对及重试预算。消息正文不可作为诊断输出。
pub struct TurnExecutionContext {
    pub session_id: SessionId,
    pub owner_id: SubjectId,
    pub workspace_id: WorkspaceId,
    pub state_version: i64,
    pub input: String,
    pub history: Vec<[String; 2]>,
    pub retry_budget_snapshot_json: Option<String>,
    pub effective_profile_json: Option<String>,
}

#[derive(Debug)]
pub enum TurnContextReadError {
    NotActive,
    ContextMismatch,
    Unavailable,
    Backend(Box<dyn Error + Send + Sync>),
}

impl fmt::Display for TurnContextReadError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::NotActive => "turn is not active",
            Self::ContextMismatch => "scope does not match the stored turn",
            Self::Unavailable => "turn context service is unavailable",
            Self::Backend(_) => "persistent turn context could not be read",
        })
    }
}

impl Error for TurnContextReadError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Backend(error) => Some(error.as_ref()),
            _ => None,
        }
    }
}

#[derive(Clone, Copy)]
pub struct TurnDispatchRequest<'a> {
    pub turn_id: &'a str,
    pub session_id: &'a str,
    pub expected_state_version: i64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TurnProviderBinding {
    pub plugin_id: String,
    pub plugin_version: String,
    pub config_digest: String,
    pub model: Option<ModelRef>,
}

pub trait TurnContextReader: Send + Sync {
    /// 在领取执行租约前读取当前的关闭或故障门禁。此检查不等待数据库锁。
    fn check_execution_health(&self) -> Result<(), TurnContextReadError>;

    /// 只读取匹配主体、会话和工作区的活动 Turn。当前输入保留，历史只返回
    /// 可见分支中已完成且预算允许的完整消息对。没有当前输入时返回 None。
    fn read_context(
        &self,
        request: TurnContextRequest<'_>,
    ) -> Result<Option<TurnExecutionContext>, TurnContextReadError>;

    /// 在同一读视图校验会话和状态版本，再读取固定装配。
    /// 执行、审批续跑和审批续期分别允许 Running、WaitingApproval 和 Suspended。
    /// 只有活动版本没有历史绑定时才返回 None。
    fn read_dispatch_binding(
        &self,
        request: TurnDispatchRequest<'_>,
    ) -> Result<Option<TurnProviderBinding>, TurnContextReadError>;
}

pub struct ProviderTurnScope<'a> {
    pub turn_id: &'a str,
    pub session_id: &'a str,
    pub turn_version: i64,
    pub owner_id: &'a str,
    pub workspace_id: &'a str,
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub struct ProviderConfigBinding<'a> {
    pub plugin_id: &'a str,
    pub plugin_version: &'a str,
    pub config_digest: &'a str,
}

#[derive(Debug)]
pub enum TurnProviderVerificationError {
    Conflict,
    Unavailable,
    Backend(Box<dyn Error + Send + Sync>),
}

impl fmt::Display for TurnProviderVerificationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Conflict => "turn scope or provider binding conflicts",
            Self::Unavailable => "turn provider verification is unavailable",
            Self::Backend(_) => "persistent provider binding could not be verified",
        })
    }
}

impl Error for TurnProviderVerificationError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Backend(error) => Some(error.as_ref()),
            _ => None,
        }
    }
}

pub trait TurnProviderVerifier: Send + Sync {
    /// 已固定的模型凭据只允许在原作用域消费。旧记录没有作用域时允许继续校验配置。
    fn verify_credential_scope(
        &self,
        turn: &str,
        scope: Option<&str>,
    ) -> Result<(), TurnProviderVerificationError>;

    /// 同一事务确认活动版本、归属和完整装配。仅首次派发旧记录时允许补写固定身份。
    fn verify_provider_binding(
        &self,
        scope: &ProviderTurnScope<'_>,
        binding: Option<ProviderConfigBinding<'_>>,
        pin_if_missing: bool,
    ) -> Result<(), TurnProviderVerificationError>;
}

/// 读取与复验由同一可信实例发布，执行过程中沿用它的代次。
pub trait TurnContextStore: TurnContextReader + TurnProviderVerifier {}

impl<T: TurnContextReader + TurnProviderVerifier> TurnContextStore for T {}
