//! 实时进度的类型与重建。
//!
//! 类型化领域事件已改由插件经注册器映射（`EventMapping::envelope_typed`）发布，
//! 总线不再自挂监听。本模块保留进程内进度（实时预览）的类型，以及信封路径
//! 落账时按事件名从载荷重建进度的入口——任何写入路径都保预览。

use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
use cordis_plugin_sdk::Event as _;
use core_contracts::sse_event::EventAppendInput;

/// 成功写入且经过可见性与归属校验的运行进度。仅在同步回调期间借用领域事件。
#[derive(Clone, Copy)]
pub enum AcceptedProgress<'a> {
    Chunk(&'a ev::LlmChunkReceived),
    Block(&'a ev::LlmBlockReceived),
    ToolCompleted(&'a ev::ToolCallCompleted),
    ToolProgress(&'a ev::ToolCallProgress),
}

/// 从落账输入重建的进程内进度：信封路径（注册器发布）不携带 typed 载荷，
/// 总线按事件名从载荷反序列化，实时预览不因迁移断链。
pub(super) enum ReconstructedProgress {
    Chunk(ev::LlmChunkReceived),
    Block(ev::LlmBlockReceived),
    ToolCompleted(ev::ToolCallCompleted),
    ToolProgress(ev::ToolCallProgress),
}

/// 按事件名从落账载荷重建进度；非进度事件返回 `None`。
pub(super) fn reconstruct_progress(input: &EventAppendInput) -> Option<ReconstructedProgress> {
    match input.event_type.as_str() {
        ev::LlmChunkReceivedEvent::NAME => serde_json::from_value(input.payload.clone())
            .ok()
            .map(ReconstructedProgress::Chunk),
        ev::LlmBlockReceivedEvent::NAME => serde_json::from_value(input.payload.clone())
            .ok()
            .map(ReconstructedProgress::Block),
        ev::ToolCallCompletedEvent::NAME => serde_json::from_value(input.payload.clone())
            .ok()
            .map(ReconstructedProgress::ToolCompleted),
        ev::ToolCallProgressEvent::NAME => serde_json::from_value(input.payload.clone())
            .ok()
            .map(ReconstructedProgress::ToolProgress),
        _ => None,
    }
}
