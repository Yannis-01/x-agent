//! 会话生命周期投影及版本化归档、恢复命令。

use super::{Screen, safe_line};
use crate::{
    Result,
    command::request_id,
    stream::{is_session_recovery_required, requires_recovery},
};
use agent_client_sdk::{Client, ClientError, Event, SessionLifecycleCommand, SessionSnapshot};
use std::io::{self, Write};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Action {
    Archive,
    Restore,
}

#[derive(Default)]
pub(super) struct Lifecycle {
    current: Option<(String, i64)>,
    pending: Option<(Action, SessionLifecycleCommand)>,
    retention_until_utc: Option<String>,
}

impl Lifecycle {
    fn observe(&mut self, state: &str, version: i64) -> bool {
        if state.is_empty()
            || version < 0
            || self
                .current
                .as_ref()
                .is_some_and(|(_, known)| *known >= version)
        {
            return false;
        }
        self.current = Some((state.to_owned(), version));
        self.pending = None;
        true
    }

    fn command(&mut self, action: Action) -> Result<SessionLifecycleCommand> {
        let Some((state, version)) = self.current.as_ref() else {
            return Err("当前会话的生命周期版本尚未确认。".into());
        };
        match action {
            Action::Archive if !matches!(state.as_str(), "Active" | "Idle") => {
                return Err("当前会话无法归档。".into());
            }
            Action::Restore if state != "Archived" => return Err("只有已归档会话可以恢复。".into()),
            _ => {}
        }
        if let Some((pending, command)) = &self.pending
            && *pending == action
            && command.state_version == *version
        {
            return Ok(command.clone());
        }
        let id = request_id()?;
        let command = SessionLifecycleCommand {
            request_id: id.clone().into(),
            idempotency_key: id.into(),
            state_version: *version,
        };
        self.pending = Some((action, command.clone()));
        Ok(command)
    }
}

impl<W: Write> Screen<W> {
    pub(crate) fn require_open_session(&self) -> Result<()> {
        match self
            .lifecycle
            .current
            .as_ref()
            .map(|(state, _)| state.as_str())
        {
            Some("Active" | "Idle") => Ok(()),
            Some("Archived") => Err("会话已归档。请先使用 /restore 恢复会话。".into()),
            _ => Err("尚未确认会话可写。请重新打开会话。".into()),
        }
    }

    pub(super) fn write_lifecycle_status(&mut self) -> io::Result<()> {
        if let Some((state, version)) = &self.lifecycle.current {
            self.line(&format!("会话状态 {} (版本 {version})。", safe_line(state)))?;
        }
        Ok(())
    }

    pub(super) fn write_retention_status(&mut self) -> io::Result<()> {
        let Some((state, _)) = self.lifecycle.current.as_ref() else {
            return Ok(());
        };
        if matches!(state.as_str(), "Active" | "Idle" | "Archived") {
            match &self.lifecycle.retention_until_utc {
                Some(deadline) => writeln!(self.output, "会话保留截止时间 {deadline}。")?,
                None => writeln!(self.output, "会话保留截止时间未知。")?,
            }
        }
        Ok(())
    }

    pub(crate) fn observe_session_snapshot(&mut self, snapshot: &SessionSnapshot) {
        if snapshot.session_id == self.session.as_str() {
            // 重连快照可能来自未公布保留期的旧服务，缺值时撤下之前的日期。
            self.lifecycle.retention_until_utc = if requires_recovery(snapshot) {
                None
            } else {
                snapshot
                    .retention_until_unix_seconds
                    .and_then(|seconds| OffsetDateTime::from_unix_timestamp(seconds).ok())
                    .and_then(|deadline| deadline.format(&Rfc3339).ok())
            };
            self.observe_lifecycle(&snapshot.state, snapshot.state_version);
        }
    }

    pub(super) fn observe_lifecycle_event(&mut self, event: &Event) {
        let expected = match event.event_type.as_str() {
            "SessionArchived" => "Archived",
            "SessionRestored" => "Active",
            _ => return,
        };
        if event.event_version == 1
            && event.turn_id.is_none()
            && let Some(payload) = &event.payload
            && payload["state"].as_str() == Some(expected)
            && let Some(version) = payload["state_version"].as_i64()
        {
            self.observe_lifecycle(expected, version);
        }
    }

    fn observe_lifecycle(&mut self, state: &str, version: i64) {
        // 归档回执和重连快照可能比待回放的事件更新，禁止用旧版本解锁写入。
        if self.lifecycle.observe(state, version) && state == "Archived" {
            self.approval = Default::default();
        }
    }

    pub(crate) async fn change_lifecycle(&mut self, client: &Client, action: Action) -> Result<()> {
        let command = self.lifecycle.command(action)?;
        let outcome = match action {
            Action::Archive => client.archive_session(&self.session, &command).await,
            Action::Restore => client.restore_session(&self.session, &command).await,
        };
        match outcome {
            Ok(receipt) => {
                self.lifecycle.pending = None;
                self.observe_lifecycle(&receipt.state, receipt.state_version);
                self.write_lifecycle_status()?;
                Ok(())
            }
            Err(error) => {
                // 未确定结果或明确可重试时，下一次使用同动作、同版本的原请求。
                let rejected = match &error {
                    ClientError::Api(problem) if !problem.retryable => Some(problem.status),
                    ClientError::HttpStatus(status) => Some(*status),
                    _ => None,
                };
                if matches!(rejected, Some(400..=499)) && !matches!(rejected, Some(429)) {
                    self.lifecycle.pending = None;
                }
                if rejected == Some(409) && !is_session_recovery_required(&error) {
                    let snapshot = client.get_snapshot(&self.session).await?;
                    self.observe_session_snapshot(&snapshot);
                    self.write_lifecycle_status()?;
                }
                Err(error.into())
            }
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/screen/lifecycle/tests.rs"]
mod tests;
