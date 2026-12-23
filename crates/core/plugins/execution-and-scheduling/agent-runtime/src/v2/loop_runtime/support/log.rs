//! Loop 模块的诊断日志配置：统一日志 target 和诊断开关。

/// Agent Runtime 诊断事件的统一日志 target；宿主按它把 Loop 日志写入滚动文件。
pub const LOG_TARGET: &str = "codeagent_agent_runtime";
