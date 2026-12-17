//! 超限错误识别：判断续推询问携带的错误是否为上下文超限。

use agent_runtime_contracts::execution_and_scheduling::{LoopError, LoopErrorReason};

/// 续推询问携带的错误是否为上下文超限。
///
/// 模型请求因超限失败时，agent-runtime 已把它映射为 `LoopErrorReason::ContextLimitExceeded`
/// （`llm_request_invoke.rs` 的 `finish_reason`），这里只判断这一种错误原因。
///
/// 上游 413 目前要带 `context_length_exceeded` / `context_window_exceeded` 错误码才会被归到
/// 这一类的上游失败；设计要求识别的其余超限变体（含不带错误码的 413）由模型侧补齐归类，
/// 补齐后不需要改动这里。
pub(crate) fn is_context_limit_error(error: Option<&LoopError>) -> bool {
    match error {
        Some(error) => matches!(error.reason, LoopErrorReason::ContextLimitExceeded),
        None => false,
    }
}

// TODO(compact-reactive): 媒体超限分支未实现。设计要求识别媒体超限错误并在调用模型前剥离图片，
// 受保护尾部仍有图片时返回 `media_unstrippable`。本仓的运行时错误只带 `LoopErrorReason` 与
// 公开错误码，媒体超限没有独立的错误原因，依赖 agent-runtime 与契约仓补充错误细分后实现。

// NOTE(compact-reactive): 请求来源守卫当前没有触发输入。设计要求压缩自身的请求不再触发响应式
// 压缩（来源为 `compact` 时跳过），但本仓压缩引擎的摘要生成不经过 agent-runtime 的轮次循环，
// 不会发布续推询问，因此没有需要判定的来源。若日后压缩请求也进入续推询问（例如压缩内部改走
// 轮次循环），补点就在本文件的 `is_context_limit_error` 旁边：新增
// `is_compact_originated(source)` 之类的判定，并在 `reactive.rs` 的 `on_loop_continuation`
// 里与超限判定一起短路。

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/compact_reactive/detect.rs"]
mod tests;
