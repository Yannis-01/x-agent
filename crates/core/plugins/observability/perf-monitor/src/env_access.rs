//! 五个配置环境变量的声明与读取，全部以本插件的身份登记。

use environment_management_contracts::Field;
use std::{env::VarError, io};

const MONITOR: &str = "CODEAGENT_PERF_MONITOR";
const SAMPLE_INTERVAL_MS: &str = "CODEAGENT_PERF_SAMPLE_INTERVAL_MS";
const MAX_FILE_BYTES: &str = "CODEAGENT_PERF_MAX_FILE_BYTES";
const MAX_RING_EVENTS: &str = "CODEAGENT_PERF_MAX_RING_EVENTS";
const LOG_PATH: &str = "CODEAGENT_PERF_LOG_PATH";

environment_management_contracts::declare!(
    crate::PLUGIN_ID,
    Field::new(MONITOR)
        .description("Enables the perf monitor gate; one of true, 1 or yes, case-insensitive."),
    Field::new(SAMPLE_INTERVAL_MS)
        .description("Sampling interval in whole positive milliseconds; invalid falls back to 1000."),
    Field::new(MAX_FILE_BYTES)
        .description("JSONL rotation threshold in whole positive bytes; invalid falls back to 20 MiB."),
    Field::new(MAX_RING_EVENTS)
        .description("Ring buffer capacity as a whole positive count; invalid falls back to 1000."),
    Field::new(LOG_PATH)
        .description("Full JSONL log path override; an empty value disables file writing."),
);

/// 读取一个文本变量；未设置时为空，读取失败时返回错误。
fn text(name: &str) -> io::Result<Option<String>> {
    match ENVIRONMENT.var(name) {
        Ok(value) => Ok(Some(value)),
        Err(VarError::NotPresent) => Ok(None),
        Err(VarError::NotUnicode(_)) => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "environment value is not Unicode",
        )),
    }
}

/// 监控开关变量的取值。
pub(crate) fn monitor_enabled() -> io::Result<Option<String>> {
    text(MONITOR)
}

/// 采样间隔变量的取值。
pub(crate) fn sample_interval_ms() -> io::Result<Option<String>> {
    text(SAMPLE_INTERVAL_MS)
}

/// 轮转阈值变量的取值。
pub(crate) fn max_file_bytes() -> io::Result<Option<String>> {
    text(MAX_FILE_BYTES)
}

/// 环形缓冲容量变量的取值。
pub(crate) fn max_ring_events() -> io::Result<Option<String>> {
    text(MAX_RING_EVENTS)
}

/// 日志路径变量的取值。
pub(crate) fn log_path() -> io::Result<Option<String>> {
    text(LOG_PATH)
}
