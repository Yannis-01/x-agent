use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
use core_contracts::sse_event::{EventAppendError, EventAppendInput};

// 宿主负责把领域事件投影成公开载荷，运行时只保留业务事件及真实 Scope。
pub enum RuntimePublicEvent {
    Block(ev::LlmBlockReceived),
    Chunk(ev::LlmChunkReceived),
    ToolCompleted(ev::ToolCallCompleted),
    ToolProgress(ToolCallProgress),
}

/// One running tool call reported a progress snapshot.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolCallProgress {
    pub session_id: core_contracts::SessionId,
    pub message_id: String,
    pub call_id: String,
    pub output: String,
    pub full_output: String,
    pub elapsed_time: f64,
    pub line_count: u64,
    pub byte_count: u64,
}

pub struct RuntimePublicEvents {
    pub project: fn(&RuntimePublicEvent) -> Result<Option<EventAppendInput>, EventAppendError>,
}

impl cordis_rs::Service for RuntimePublicEvents {
    const NAME: &'static str = "codeagent.runtime-public-events";
}
