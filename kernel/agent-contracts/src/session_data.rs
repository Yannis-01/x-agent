//! Session 分支创建与已发布消息读取的可信存储端口。

use std::{error::Error, fmt, io};

#[derive(Clone, Copy)]
pub struct SessionBranchCommand<'a> {
    pub session_id: &'a str,
    /// 启动器可以查询所有本机 Session。设备请求必须绑定到已认证主体。
    pub owner_id: Option<&'a str>,
    pub branch_id: &'a str,
    pub parent_branch_id: Option<&'a str>,
    pub fork_event_id: Option<&'a str>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BranchCreateError {
    NotFound,
    Conflict,
    Busy,
    RecoveryRequired,
    Unavailable,
}

impl fmt::Display for BranchCreateError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::NotFound => "session, parent branch or fork event not found",
            Self::Conflict => "branch or session state conflicts",
            Self::Busy => "session write is temporarily busy",
            Self::RecoveryRequired => "session requires recovery",
            Self::Unavailable => "branch storage is unavailable",
        })
    }
}

impl Error for BranchCreateError {}

pub trait SessionBranchWriter: Send + Sync {
    /// 在一个事务中核对主体、命令重放、会话状态和切点，再提交分支及创建事实。
    fn create_checked_branch(
        &self,
        command: SessionBranchCommand<'_>,
    ) -> Result<(), BranchCreateError>;
}

#[derive(Clone, Copy)]
pub struct SessionMessageQuery<'a> {
    pub session_id: &'a str,
    pub message_id: &'a str,
    /// 与分支命令相同，将已认证的设备身份限定在相应 Session 内。
    pub owner_id: Option<&'a str>,
}

/// 完成事实引用的公开助手正文。正文不进入诊断消息。
pub struct CompletedSessionMessage {
    pub turn_id: String,
    pub text: String,
}

pub trait SessionMessageReader: Send + Sync {
    /// 用同一读视图核对主体及会话、分支、Turn 和当前版本的完成事实绑定。
    fn completed_message(
        &self,
        query: SessionMessageQuery<'_>,
    ) -> io::Result<Option<CompletedSessionMessage>>;
}
