//! 只投影当前连接的受限实时信号。助手正文仍从持久消息接口读取。

use super::{Screen, TurnState, safe_line};
use agent_client_sdk::Event;
use agent_contracts::Durability;
use serde::Deserialize;
use std::{
    collections::VecDeque,
    io::{self, Write},
};

const MAX_TOKEN_BYTES: usize = 4 * 1024;
const ACTIVE_DRAFT_LIMIT: usize = 16;
const RECENT_TERMINAL_TURNS: usize = 64;

#[cfg(test)]
#[path = "../../tests/unit/screen/transient/tests.rs"]
mod tests;

#[derive(Default)]
pub(super) struct LivePreview {
    stream_sequence: i64,
    drafts: VecDeque<(String, Option<TokenPosition>)>,
    finished: VecDeque<String>,
}

#[derive(Clone, Copy)]
struct TokenPosition {
    version: i64,
    index: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Token<'a> {
    text: &'a str,
    token_index: u64,
    turn_state_version: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Progress {
    operation: Operation,
    phase: Phase,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Operation {
    Uppercase,
    CountCharacters,
    SaveArtifact,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Started,
    Completed,
    ApprovalRequired,
    Denied,
    Failed,
}

enum Render<'a> {
    Token { text: &'a str, incomplete: bool },
    Tool(Progress),
}

impl LivePreview {
    fn accept<'a>(
        &mut self,
        event: &'a Event,
        turn: &str,
        state: Option<&TurnState>,
    ) -> Option<Render<'a>> {
        let sequence = event.stream_sequence?;
        if event.durability != Durability::Transient
            || event.event_version != 1
            || event.sequence.is_some()
            || event.cursor.is_some()
            || event.payload_digest.is_some()
            || sequence <= self.stream_sequence
            || turn.trim().is_empty()
            || turn.chars().any(char::is_control)
            || self.finished.iter().any(|id| id == turn)
        {
            return None;
        }
        let payload = event.payload.as_ref()?;
        let previous = self
            .drafts
            .iter()
            .find(|(id, _)| id == turn)
            .and_then(|(_, mark)| *mark);
        let (mark, render) = match event.event_type.as_str() {
            "Token" => {
                let token = Token::deserialize(payload).ok()?;
                let mark = TokenPosition {
                    version: token.turn_state_version,
                    index: token.token_index,
                };
                if token.text.is_empty()
                    || token.text.len() > MAX_TOKEN_BYTES
                    || mark.index == 0
                    || mark.version < 0
                    || state.is_some_and(|known| {
                        mark.version < known.state_version
                            || (mark.version == known.state_version && known.state != "Running")
                    })
                    || previous.is_some_and(|last| {
                        mark.version < last.version
                            || (mark.version == last.version && mark.index <= last.index)
                    })
                {
                    return None;
                }
                // 实时信号可能早于持久状态到达。较新的尝试或断开的索引都开启独立后缀。
                let previous_index = previous
                    .filter(|last| last.version == mark.version)
                    .map_or(0, |last| last.index);
                (
                    Some(mark),
                    Render::Token {
                        text: token.text,
                        incomplete: previous_index.checked_add(1) != Some(mark.index),
                    },
                )
            }
            "ToolProgress" if state.is_none_or(|known| known.state == "Running") => {
                (previous, Render::Tool(Progress::deserialize(payload).ok()?))
            }
            _ => return None,
        };
        self.stream_sequence = sequence;
        self.drafts.retain(|(id, _)| id != turn);
        self.drafts.push_back((turn.to_owned(), mark));
        if self.drafts.len() > ACTIVE_DRAFT_LIMIT {
            self.drafts.pop_front();
        }
        Some(render)
    }

    pub(super) fn observe_state(&mut self, turn: &str, state: &TurnState) {
        if matches!(state.state.as_str(), "Completed" | "Failed" | "Cancelled") {
            self.drafts.retain(|(id, _)| id != turn);
            if !self.finished.iter().any(|id| id == turn) {
                self.finished.push_back(turn.to_owned());
                if self.finished.len() > RECENT_TERMINAL_TURNS {
                    self.finished.pop_front();
                }
            }
            return;
        }
        // 较晚送达的旧状态不能清除已收到的较新尝试。终态已单独收束。
        self.drafts.retain(|(id, mark)| {
            id != turn
                || if state.state == "Running" {
                    mark.is_none_or(|mark| mark.version >= state.state_version)
                } else {
                    mark.is_some_and(|mark| mark.version > state.state_version)
                }
        });
    }

    fn clear(&mut self) -> bool {
        self.stream_sequence = 0;
        let changed = !self.drafts.is_empty();
        self.drafts.clear();
        changed
    }
}

impl<W: Write> Screen<W> {
    pub(super) fn render_live(&mut self, event: &Event) -> io::Result<()> {
        if event.session_id != self.session {
            return Ok(());
        }
        let Some(turn) = event.turn_id.as_deref() else {
            return Ok(());
        };
        let Some(render) = self.live.accept(event, turn, self.turns.get(turn)) else {
            return Ok(());
        };
        match render {
            Render::Token { text, incomplete } => {
                let description = if incomplete {
                    "（有缺片，以下为连续后缀）"
                } else {
                    ""
                };
                self.line(&format!("临时回复 {}{description}：", safe_line(turn)))?;
                self.body(text)
            }
            Render::Tool(Progress { operation, phase }) => {
                let operation = match operation {
                    Operation::Uppercase => "转为大写",
                    Operation::CountCharacters => "统计字符",
                    Operation::SaveArtifact => "保存产物",
                };
                let phase = match phase {
                    Phase::Started => "执行中",
                    Phase::Completed => "执行完成",
                    Phase::ApprovalRequired => "等待审批",
                    Phase::Denied => "已拒绝",
                    Phase::Failed => "执行失败",
                };
                self.line(&format!(
                    "临时工具进度 {}：{operation} · {phase}",
                    safe_line(turn)
                ))
            }
        }
    }

    pub(crate) fn clear_live(&mut self) -> io::Result<()> {
        if self.live.clear() {
            self.line("临时预览已清空。")?;
        }
        Ok(())
    }
}
