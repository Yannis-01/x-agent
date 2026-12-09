use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
use core_contracts::sse_event::{EventAppendError, EventAppendInput};

// 宿主负责把领域事件投影成公开载荷，运行时只保留业务事件及真实 Scope。
pub enum RuntimePublicEvent {
    Block(ev::LlmBlockReceived),
    Chunk(ev::LlmChunkReceived),
    ToolCompleted(ev::ToolCallCompleted),
}

pub struct RuntimePublicEvents {
    pub project: fn(&RuntimePublicEvent) -> Result<Option<EventAppendInput>, EventAppendError>,
}

impl cordis_rs::Service for RuntimePublicEvents {
    const NAME: &'static str = "codeagent.runtime-public-events";
}
