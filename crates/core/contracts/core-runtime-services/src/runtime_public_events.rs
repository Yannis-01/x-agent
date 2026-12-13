use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
use core_contracts::sse_event::{EventAppendError, EventAppendInput};

// 宿主负责把领域事件投影成公开载荷，运行时只保留业务事件及真实 Scope。
pub enum RuntimePublicEvent {
    Block(ev::LlmBlockReceived),
    Chunk(ev::LlmChunkReceived),
    ToolCompleted(ev::ToolCallCompleted),
    ToolProgress(ToolCallProgress),
    /// A tool call changed one file; `FileWatcherUpdated` describes the same
    /// change as a file-system operation.
    FileEdited(ToolCallFileEdit),
    FileWatcherUpdated(ToolCallFileEdit),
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

/// One file change committed by one tool call.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolCallFileEdit {
    pub session_id: core_contracts::SessionId,
    pub call_id: String,
    pub tool_name: String,
    pub path: String,
    pub operation: FileEditOperation,
}

/// The file-system operation behind one reported change.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FileEditOperation {
    /// The file did not exist before the call.
    Add,
    /// The file existed and its content was replaced.
    Change,
}

pub type RuntimeProjection =
    dyn Fn(&RuntimePublicEvent) -> Result<Option<EventAppendInput>, EventAppendError> + Send + Sync;
pub struct RuntimePublicEvents {
    pub project: std::sync::Arc<RuntimeProjection>,
}

impl cordis_rs::Service for RuntimePublicEvents {
    const NAME: &'static str = "codeagent.runtime-public-events";
}
