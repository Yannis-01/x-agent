//! 启动参数和显式用户命令。写操作均通过 SDK 发送。

use crate::{
    Result,
    screen::{Screen, SessionLifecycleAction},
};
use core_contracts::{ApprovalDecisionKind, CancelTurn, CreateSession, ResumeTurn, SessionId};
use core_sdk::Client;
use std::{fmt::Write as _, io};

pub enum Startup {
    Interactive,
    Help,
    Maintenance,
    New(CreateSession),
    Open(SessionId),
}

impl Startup {
    pub fn parse(args: &[String]) -> Result<Self> {
        let args: Vec<_> = args.iter().map(String::as_str).collect();
        match args.as_slice() {
            [] => Ok(Self::Interactive),
            ["--help" | "-h"] => Ok(Self::Help),
            ["maintenance"] => Ok(Self::Maintenance),
            ["new", workspace, profile, title] => Self::new_session(workspace, profile, title),
            ["open", session] if !session.trim().is_empty() => Ok(Self::Open((*session).into())),
            _ => Err("启动参数无效。使用 --help 查看用法。".into()),
        }
    }

    pub fn new_session(workspace: &str, profile: &str, title: &str) -> Result<Self> {
        let id = request_id()?;
        Ok(Self::New(CreateSession {
            request_id: id.clone().into(),
            idempotency_key: id.into(),
            workspace_id: workspace.into(),
            title: title.into(),
            config_profile: profile.into(),
        }))
    }
}

pub enum Command<'a> {
    Empty,
    Help,
    Quit,
    Status,
    Update(crate::product_update::Action),
    Approval,
    DecideApproval(ApprovalDecisionKind),
    Notifications(bool),
    ReadNotification(&'a str),
    Artifacts(bool),
    SessionLifecycle(SessionLifecycleAction),
    Submit(&'a str),
    Cancel(&'a str),
    Resume(&'a str),
    Message(&'a str),
}

impl<'a> Command<'a> {
    pub fn parse(line: &'a str) -> std::result::Result<Self, &'static str> {
        if line.trim().is_empty() {
            return Ok(Self::Empty);
        }
        if line.starts_with("//") {
            return Ok(Self::Submit(&line[1..]));
        }
        if !line.starts_with('/') {
            return Ok(Self::Submit(line));
        }
        let (name, target) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        match (name, target.trim()) {
            ("/help", "") => Ok(Self::Help),
            ("/quit", "") => Ok(Self::Quit),
            ("/status", "") => Ok(Self::Status),
            ("/update", "") => Ok(Self::Update(crate::product_update::Action::Prompt)),
            ("/update", "check") => Ok(Self::Update(crate::product_update::Action::Check)),
            ("/update", "prepare") => Ok(Self::Update(crate::product_update::Action::Prepare)),
            ("/update", "apply" | "--force" | "-f") => {
                Ok(Self::Update(crate::product_update::Action::Apply))
            }
            ("/archive", "") => Ok(Self::SessionLifecycle(SessionLifecycleAction::Archive)),
            ("/restore", "") => Ok(Self::SessionLifecycle(SessionLifecycleAction::Restore)),
            ("/approval", "") => Ok(Self::Approval),
            ("/approval", "yes") => Ok(Self::DecideApproval(ApprovalDecisionKind::Approved)),
            ("/approval", "deny") => Ok(Self::DecideApproval(ApprovalDecisionKind::Denied)),
            ("/approval", "cancel") => Ok(Self::DecideApproval(ApprovalDecisionKind::Cancelled)),
            ("/notifications", "") => Ok(Self::Notifications(false)),
            ("/notifications", "next") => Ok(Self::Notifications(true)),
            ("/artifacts", "") => Ok(Self::Artifacts(false)),
            ("/artifacts", "next") => Ok(Self::Artifacts(true)),
            ("/notification-read", id) if !id.is_empty() => Ok(Self::ReadNotification(id)),
            ("/cancel", turn) if !turn.is_empty() => Ok(Self::Cancel(turn)),
            ("/resume", turn) if !turn.is_empty() => Ok(Self::Resume(turn)),
            ("/message", message) if !message.is_empty() => Ok(Self::Message(message)),
            _ => Err("命令无效。使用 /help 查看用法。"),
        }
    }

    pub async fn execute(self, client: &Client, screen: &mut Screen<impl io::Write>) -> Result<()> {
        if matches!(
            self,
            Self::Submit(_) | Self::Cancel(_) | Self::Resume(_) | Self::DecideApproval(_)
        ) {
            screen.require_open_session()?;
        }
        match self {
            Self::Empty | Self::Help | Self::Quit | Self::Update(_) => {}
            Self::Status => crate::status::show(client, screen).await?,
            Self::Approval => screen.show_approval(client).await?,
            Self::DecideApproval(decision) => screen.decide_approval(client, decision).await?,
            Self::Notifications(next) => screen.show_notifications(client, next).await?,
            Self::ReadNotification(id) => screen.read_notification(client, id).await?,
            Self::Artifacts(next) => screen.show_artifacts(client, next).await?,
            Self::SessionLifecycle(action) => screen.change_lifecycle(client, action).await?,
            Self::Submit(input) => screen.submit_input(client, input).await?,
            Self::Cancel(turn) => {
                let version = screen.turn_version(turn)?;
                let id = request_id()?;
                client
                    .cancel_turn(&CancelTurn {
                        request_id: id.clone().into(),
                        idempotency_key: id.into(),
                        turn_id: turn.into(),
                        reason: "用户通过终端取消".into(),
                        state_version: version,
                    })
                    .await?;
            }
            Self::Resume(turn) => {
                let version = screen.turn_version(turn)?;
                let id = request_id()?;
                client
                    .resume_turn(&ResumeTurn {
                        request_id: id.clone().into(),
                        idempotency_key: id.into(),
                        turn_id: turn.into(),
                        state_version: version,
                    })
                    .await?;
            }
            Self::Message(message) => screen.message(client, message, None).await?,
        }
        Ok(())
    }
}

pub(crate) fn request_id() -> Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| "无法生成请求 ID。")?;
    let mut id = String::from("tui-");
    for byte in bytes {
        write!(id, "{byte:02x}")?;
    }
    Ok(id)
}

#[cfg(test)]
#[path = "../tests/unit/command/tests.rs"]
mod tests;
