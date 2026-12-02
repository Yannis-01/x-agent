//! 由公开快照和事件驱动的终端展示。

mod approval;
mod artifacts;
mod lifecycle;
mod notifications;
mod submission;
mod transient;

use core_contracts::{Durability, SessionId, SubmitTurn};
use core_sdk::{Client, Event, SessionSnapshot};
pub(crate) use lifecycle::Action as SessionLifecycleAction;
use serde::Deserialize;
use std::{
    collections::{BTreeMap, VecDeque},
    io::{self, Write},
};

const RECENT_MESSAGES: usize = 20;

pub struct Screen<W> {
    session: SessionId,
    turns: BTreeMap<String, TurnState>,
    seen_messages: VecDeque<String>,
    sequence: i64,
    lifecycle: lifecycle::Lifecycle,
    approval: approval::ApprovalPrompt,
    notifications: notifications::NotificationInbox,
    artifact_page_after: Option<String>,
    pending_submissions: VecDeque<SubmitTurn>,
    live: transient::LivePreview,
    output: W,
}

#[derive(Default, Deserialize)]
struct SnapshotData {
    #[serde(default)]
    active_turns: Vec<SnapshotTurn>,
    #[serde(default)]
    messages: Vec<SnapshotMessage>,
}

impl SnapshotData {
    fn decode(snapshot: &SessionSnapshot) -> serde_json::Result<Self> {
        Ok(snapshot
            .snapshot_json
            .as_deref()
            .map(serde_json::from_str)
            .transpose()?
            .unwrap_or_default())
    }
}

pub(crate) fn can_restore_snapshot(snapshot: &SessionSnapshot) -> bool {
    SnapshotData::decode(snapshot).is_ok()
}

#[derive(Deserialize)]
struct SnapshotTurn {
    turn_id: String,
    #[serde(flatten)]
    state: TurnState,
}

#[derive(Deserialize)]
struct TurnState {
    state: String,
    state_version: i64,
}

#[derive(Deserialize)]
struct SnapshotMessage {
    message_id: String,
    turn_id: Option<String>,
    role: String,
}

impl<W: Write> Screen<W> {
    pub fn new(session: SessionId, output: W) -> Self {
        Self {
            session,
            turns: BTreeMap::new(),
            seen_messages: VecDeque::new(),
            sequence: 0,
            lifecycle: lifecycle::Lifecycle::default(),
            approval: approval::ApprovalPrompt::default(),
            notifications: notifications::NotificationInbox::default(),
            artifact_page_after: None,
            pending_submissions: VecDeque::new(),
            live: transient::LivePreview::default(),
            output,
        }
    }

    pub fn session(&self) -> &SessionId {
        &self.session
    }

    pub fn turn_version(&self, turn: &str) -> Result<i64, &'static str> {
        self.turns
            .get(turn)
            .map(|state| state.state_version)
            .ok_or("当前会话尚未收到此活动 Turn 的版本。可使用 /status 查看。")
    }

    pub fn status(&mut self) -> io::Result<()> {
        self.write_lifecycle_status()?;
        self.write_retention_status()?;
        writeln!(self.output, "持久事件序号 {}。", self.sequence)?;
        for (turn, state) in &self.turns {
            writeln!(
                self.output,
                "{} {} (版本 {})",
                safe_line(turn),
                safe_line(&state.state),
                state.state_version
            )?;
        }
        Ok(())
    }

    pub fn line(&mut self, text: &str) -> io::Result<()> {
        writeln!(self.output, "{text}")
    }

    pub fn flush(&mut self) -> io::Result<()> {
        self.output.flush()
    }

    pub(crate) fn output_mut(&mut self) -> &mut W {
        &mut self.output
    }

    pub(crate) fn session_recovery_required(&mut self) -> io::Result<()> {
        self.clear_live()?;
        self.live = transient::LivePreview::default();
        self.clear_connection_pins();
        self.pending_submissions.clear();
        self.turns.clear();
        self.seen_messages.clear();
        self.sequence = 0;
        self.lifecycle = lifecycle::Lifecycle::default();
        self.line("当前会话已隔离。请由可信本机操作者读取会话恢复修订，在停服并完成数据修复后执行离线确认。")?;
        self.line("codeagent-server confirm-session-recovery --data-dir <数据目录> --session-id <会话ID> --expected-revision <恢复修订>")?;
        self.flush()
    }

    pub async fn restore(
        &mut self,
        client: &Client,
        snapshot: &SessionSnapshot,
    ) -> crate::Result<()> {
        let data = SnapshotData::decode(snapshot)?;
        self.clear_live()?;
        // 快照重投影允许位置或生命周期版本因恢复回拨。
        self.lifecycle = lifecycle::Lifecycle::default();
        self.observe_session_snapshot(snapshot);
        self.sequence = snapshot.last_sequence;
        self.turns.clear();
        self.seen_messages.clear();
        // 重新投影快照时，以该快照及后续持久事实重建 Turn 边界。
        self.live = transient::LivePreview::default();
        for turn in data.active_turns {
            self.record_turn(&turn.turn_id, turn.state);
        }
        self.status()?;
        let messages = data
            .messages
            .into_iter()
            .filter(|msg| msg.role == "assistant");
        let recent: Vec<_> = messages.rev().take(RECENT_MESSAGES).collect();
        for message in recent.into_iter().rev() {
            if let Some(turn) = message.turn_id {
                self.show_output(client, &message.message_id, &turn).await?;
            }
        }
        Ok(())
    }

    pub async fn event(&mut self, client: &Client, event: Event) -> io::Result<()> {
        if event.session_id != self.session {
            return Ok(());
        }
        if event.durability == Durability::Transient {
            return self.render_live(&event);
        }
        let turn = event.turn_id.as_deref();
        let payload = event.payload.as_ref();
        if let Some(sequence) = event.sequence {
            self.sequence = sequence;
        }
        self.observe_lifecycle_event(&event);
        if event.event_type.starts_with("Turn")
            && let (Some(turn), Some(payload)) = (turn, payload)
            && payload
                .get("turn_id")
                .is_none_or(|id| id.as_str() == Some(turn))
            && let (Some(state), Some(state_version)) =
                (payload["state"].as_str(), payload["state_version"].as_i64())
        {
            self.record_turn(
                turn,
                TurnState {
                    state: state.to_owned(),
                    state_version,
                },
            );
        }

        let label = safe_line(&event.event_type);
        let text = match turn {
            Some(turn) => format!("{label} {}", safe_line(turn)),
            None => label,
        };
        self.line(&text)?;
        if event.event_type == "TurnWaitingApproval" {
            self.line("此 Turn 等待审批。使用 /approval 查看详情。")?;
        }

        if event.event_type == "TurnCompleted"
            && let (Some(turn), Some(message)) = (
                turn,
                payload.and_then(|data| data["output_message_id"].as_str()),
            )
        {
            self.flush()?;
            self.show_output(client, message, turn).await?;
        }
        Ok(())
    }

    fn record_turn(&mut self, turn: &str, state: TurnState) {
        if turn.is_empty()
            || state.state_version < 0
            || self
                .turns
                .get(turn)
                .is_some_and(|old| old.state_version >= state.state_version)
        {
            return;
        }
        self.live.observe_state(turn, &state);
        if matches!(state.state.as_str(), "Completed" | "Failed" | "Cancelled") {
            self.turns.remove(turn);
        } else {
            self.turns.insert(turn.to_owned(), state);
        }
    }

    async fn show_output(&mut self, client: &Client, id: &str, turn: &str) -> io::Result<()> {
        if self.seen_messages.iter().any(|message| message == id) {
            return Ok(());
        }
        if let Err(error) = self.message(client, id, Some(turn)).await {
            self.line(&format!(
                "无法读取答复 {}。可用 /message 重试。{}",
                safe_line(id),
                safe_line(&error.to_string()),
            ))?;
        } else {
            self.seen_messages.push_back(id.to_owned());
            if self.seen_messages.len() > RECENT_MESSAGES {
                self.seen_messages.pop_front();
            }
        }
        self.flush()
    }

    pub async fn message(
        &mut self,
        client: &Client,
        id: &str,
        expected_turn: Option<&str>,
    ) -> crate::Result<()> {
        let message = client.get_message(&self.session, id).await?;
        if expected_turn.is_some_and(|turn| turn != message.turn_id) {
            return Err("答复的 Turn ID 与事件不一致。".into());
        }
        self.line(&format!("助手 {}", safe_line(id)))?;
        self.body(&message.text)?;
        Ok(())
    }

    fn body(&mut self, body: &str) -> io::Result<()> {
        for line in body.split('\n') {
            writeln!(self.output, "  {}", safe_line(line.trim_end_matches('\r')))?;
        }
        Ok(())
    }
}

// 服务端字段和模型正文可包含终端转义序列，统一按可见文本展示。
pub fn safe_line(text: &str) -> String {
    text.chars()
        .map(|character| {
            if character.is_control() {
                '�'
            } else {
                character
            }
        })
        .collect()
}
