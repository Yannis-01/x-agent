//! Loop 模块的诊断日志配置：统一日志 target 和诊断开关。

/// Agent Runtime 诊断事件的统一日志 target；宿主按它把 Loop 日志写入滚动文件。
pub const LOG_TARGET: &str = "codeagent_agent_runtime";

/// 控制模型分片日志的环境变量；取值为 `"0"` 时关闭分片日志，其余情况（含未设置）开启。
const MODEL_CHUNKS_SWITCH: &str = "CODEAGENT_DEBUG_MODEL_CHUNKS";

/// 读取环境变量，判断本次模型请求是否记录分片日志。
///
/// 每次模型请求读取一次环境变量，因此进程启动后修改变量会在下一次请求时生效。
pub(in crate::v2::loop_runtime) fn model_chunk_logging_enabled() -> bool {
    crate::env_access::ENVIRONMENT
        .var(MODEL_CHUNKS_SWITCH)
        .as_deref()
        != Ok("0")
}
