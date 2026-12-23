//! 配置：默认值与从五个环境变量读取覆写。非法数值回退默认（对齐旧 `readPositiveNumberEnv`）。
//! 空串变量视为未设置；日志路径空串表示不写文件，未设置时用数据目录下的默认路径。

use crate::env_access;
use std::{path::PathBuf, time::Duration};

#[cfg(test)]
#[path = "../tests/unit/config/tests.rs"]
mod tests;

/// 设计规定的默认采样间隔（毫秒）。
const DEFAULT_SAMPLE_INTERVAL: Duration = Duration::from_millis(1000);
/// JSONL 轮转阈值的默认值（20 MiB）。
const DEFAULT_MAX_FILE_BYTES: u64 = 20 * 1024 * 1024;
/// 环形缓冲容量的默认值。
const DEFAULT_MAX_RING_EVENTS: usize = 1000;

/// 插件的配置：在激活时读取一次。
/// `log_path` 为 `None` 时不写文件；未设置环境变量时解析为数据目录下的默认路径。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PerfConfig {
    /// 是否启用监控：门控埋点与 status，不自动启动采样器（见变更设计 D10）。
    pub enabled: bool,
    /// 采样间隔。
    pub sample_interval: Duration,
    /// JSONL 轮转阈值（字节）。
    pub max_file_bytes: u64,
    /// 环形缓冲容量。
    pub max_ring_events: usize,
    /// JSONL 文件路径；`None` 表示不写文件。
    pub log_path: Option<PathBuf>,
}

impl Default for PerfConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            sample_interval: DEFAULT_SAMPLE_INTERVAL,
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
            max_ring_events: DEFAULT_MAX_RING_EVENTS,
            log_path: None,
        }
    }
}

/// 配置读取失败的原因。
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ConfigError {
    /// 环境变量服务不可用。
    #[error("the environment service is unavailable")]
    EnvironmentUnavailable,
}

/// 判定开关变量是否为真：`true`、`1`、`yes`，忽略大小写（对齐旧 `isEnvTruthy`，不去空白）。
pub(crate) fn is_env_truthy(value: &str) -> bool {
    let lowered = value.to_ascii_lowercase();
    matches!(lowered.as_str(), "true" | "1" | "yes")
}

/// 解析正整数毫秒；非正或非整数时为空。
pub(crate) fn parse_positive_ms(value: &str) -> Option<Duration> {
    value
        .parse::<u64>()
        .ok()
        .filter(|ms| *ms > 0)
        .map(Duration::from_millis)
}

/// 解析正整数字节数；非正或非整数时为空。
pub(crate) fn parse_positive_bytes(value: &str) -> Option<u64> {
    value.parse::<u64>().ok().filter(|bytes| *bytes > 0)
}

/// 解析正整数计数；非正或非整数时为空。
pub(crate) fn parse_positive_count(value: &str) -> Option<usize> {
    value.parse::<usize>().ok().filter(|count| *count > 0)
}

/// 已设置的变量：空串视为未设置。
fn non_empty(value: &Option<String>) -> Option<&str> {
    value.as_deref().filter(|value| !value.is_empty())
}

/// 数据目录下的默认 JSONL 路径：`<data_dir>/logs/perf/<pid>.jsonl`。
/// 旧系统的 logDir 为 `<cac>/logs`，perf 文件在其下（2026-12-22 旧 server 实测记录对齐）。
fn default_log_path(data_dir: &std::path::Path) -> PathBuf {
    data_dir
        .join("logs")
        .join("perf")
        .join(format!("{}.jsonl", std::process::id()))
}

impl PerfConfig {
    /// 以默认值为基础，用五个环境变量中已设置的项覆写；非法数值回退默认。
    pub fn from_environment(data_dir: &std::path::Path) -> Result<Self, ConfigError> {
        let unavailable = |_| ConfigError::EnvironmentUnavailable;
        let mut config = Self::default();
        if let Some(value) = non_empty(&env_access::monitor_enabled().map_err(unavailable)?) {
            config.enabled = is_env_truthy(value);
        }
        if let Some(value) = non_empty(&env_access::sample_interval_ms().map_err(unavailable)?) {
            config.sample_interval = parse_positive_ms(value).unwrap_or(DEFAULT_SAMPLE_INTERVAL);
        }
        if let Some(value) = non_empty(&env_access::max_file_bytes().map_err(unavailable)?) {
            config.max_file_bytes = parse_positive_bytes(value).unwrap_or(DEFAULT_MAX_FILE_BYTES);
        }
        if let Some(value) = non_empty(&env_access::max_ring_events().map_err(unavailable)?) {
            config.max_ring_events = parse_positive_count(value).unwrap_or(DEFAULT_MAX_RING_EVENTS);
        }
        let log_path = env_access::log_path().map_err(unavailable)?;
        config.log_path = match log_path.as_deref() {
            None => Some(default_log_path(data_dir)),
            Some("") => None,
            Some(path) => Some(PathBuf::from(path)),
        };
        Ok(config)
    }
}
