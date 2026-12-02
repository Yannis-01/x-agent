//! 可信存储的本机 Session 创建命令。Session 标识由应用层选定。

use crate::{CreateSession, ModelRef, SessionId};
use std::fmt;

#[derive(Debug, Clone, Copy)]
pub struct SessionCreateCommand<'a> {
    session_id: &'a SessionId,
    request: Option<&'a CreateSession>,
    initial_model: Option<&'a ModelRef>,
}

impl<'a> SessionCreateCommand<'a> {
    /// 缺少完整请求时沿用旧客户端的默认工作区和重复标识冲突语义。
    pub fn new(
        session_id: &'a SessionId,
        request: Option<&'a CreateSession>,
    ) -> Result<Self, SessionCreateError> {
        if request.is_some_and(|request| request.validate().is_err()) {
            return Err(SessionCreateError::InvalidRequest);
        }
        let id = session_id.as_str();
        if id.trim().is_empty() || id.contains(':') || id.chars().any(char::is_control) {
            return Err(SessionCreateError::InvalidIdentifier);
        }
        Ok(Self {
            session_id,
            request,
            initial_model: None,
        })
    }

    /// 将宿主已校验的初始选择与新会话一同提交。重放原请求不改写选择。
    pub fn with_initial_model(mut self, initial_model: &'a ModelRef) -> Self {
        self.initial_model = Some(initial_model);
        self
    }

    pub fn initial_model(self) -> Option<&'a ModelRef> {
        self.initial_model
    }

    pub fn session_id(self) -> &'a SessionId {
        self.session_id
    }

    pub fn request(self) -> Option<&'a CreateSession> {
        self.request
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionCreateError {
    InvalidRequest,
    InvalidIdentifier,
    Conflict,
    Busy,
    WorkspaceNotFound,
    Unavailable,
}

impl fmt::Display for SessionCreateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRequest => f.write_str("invalid create session request"),
            Self::InvalidIdentifier => f.write_str(
                "session_id cannot be empty or contain a cursor delimiter or control character",
            ),
            Self::Conflict => f.write_str("session already exists or the request differs"),
            Self::Busy => f.write_str("session write is temporarily busy"),
            Self::WorkspaceNotFound => f.write_str("workspace not found"),
            Self::Unavailable => f.write_str("session persistence failed"),
        }
    }
}

impl std::error::Error for SessionCreateError {}

/// 工作区归属、初始分支和完整请求的幂等回执在同一存储事务提交。
/// 这项可信内部能力接收本机应用已授权的命令。
pub trait SessionCreator: Send + Sync {
    fn create_session(&self, command: SessionCreateCommand<'_>) -> Result<(), SessionCreateError>;
}
