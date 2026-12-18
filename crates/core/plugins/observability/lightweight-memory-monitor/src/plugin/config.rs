//! 配置：设计默认值、取值校验，以及过渡期从三个环境变量读取覆盖值。
//! 契约注册表支持配置项登记后，环境变量声明与本文件的读取逻辑随之迁移。

use crate::env_access;
use std::time::Duration;

/// 设计规定的默认采样间隔。
pub(crate) const DEFAULT_SAMPLING_INTERVAL: Duration = Duration::from_secs(30);
/// 采样间隔的下限。
pub(crate) const MIN_SAMPLING_INTERVAL: Duration = Duration::from_secs(1);
/// 采样间隔的上限。
pub(crate) const MAX_SAMPLING_INTERVAL: Duration = Duration::from_secs(60);

/// 插件的配置：在激活时读取一次，运行期间不变。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MemoryMonitorConfig {
    /// 是否启用采样；启用后才有周期采集、边界点与指标登记。
    pub sampling_enabled: bool,
    /// 采样周期，也用作退役时等待退出边界点被导出的上限。
    pub sampling_interval: Duration,
    /// 是否读取宿主机内存；只影响样本，不影响指标。
    pub host_memory_enabled: bool,
}

impl Default for MemoryMonitorConfig {
    fn default() -> Self {
        Self {
            sampling_enabled: false,
            sampling_interval: DEFAULT_SAMPLING_INTERVAL,
            host_memory_enabled: false,
        }
    }
}

/// 配置取值非法的原因。
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ConfigError {
    /// 采样间隔不在 1 秒到 60 秒之间。
    #[error("sampling interval is outside 1 to 60 seconds")]
    IntervalOutOfRange,
    /// 开关变量的取值不是 true、false、1 或 0。
    #[error("a configuration switch is not true, false, 1 or 0")]
    InvalidSwitch,
    /// 环境变量服务不可用。
    #[error("the environment service is unavailable")]
    EnvironmentUnavailable,
}

/// 解析开关变量的取值：只接受 `true`、`false`、`1`、`0` 四种写法，其余为空。
pub(crate) fn parse_switch(value: &str) -> Option<bool> {
    match value {
        "true" | "1" => Some(true),
        "false" | "0" => Some(false),
        _ => None,
    }
}

/// 解析以整数秒表示的采样间隔；不是 1 到 60 的整数时为空。
pub(crate) fn parse_interval_seconds(value: &str) -> Option<Duration> {
    let seconds = value.parse::<u64>().ok()?;
    let interval = Duration::from_secs(seconds);
    (MIN_SAMPLING_INTERVAL <= interval && interval <= MAX_SAMPLING_INTERVAL).then_some(interval)
}

/// 已设置的变量：空串视为未设置。
fn non_empty(value: &Option<String>) -> Option<&str> {
    value.as_deref().filter(|value| !value.is_empty())
}

impl MemoryMonitorConfig {
    /// 检查采样间隔是否在 1 秒到 60 秒之间（含两端）。
    pub(crate) fn validate(&self) -> Result<(), ConfigError> {
        if MIN_SAMPLING_INTERVAL <= self.sampling_interval
            && self.sampling_interval <= MAX_SAMPLING_INTERVAL
        {
            Ok(())
        } else {
            Err(ConfigError::IntervalOutOfRange)
        }
    }

    /// 以设计默认值为基础，用三个环境变量中已设置的项覆盖；任一取值非法时返回错误。
    pub(crate) fn from_environment() -> Result<Self, ConfigError> {
        let unavailable = |_| ConfigError::EnvironmentUnavailable;
        let mut config = Self::default();
        let enabled = env_access::sampling_enabled().map_err(unavailable)?;
        if let Some(value) = non_empty(&enabled) {
            config.sampling_enabled = parse_switch(value).ok_or(ConfigError::InvalidSwitch)?;
        }
        let seconds = env_access::sampling_interval_seconds().map_err(unavailable)?;
        if let Some(value) = non_empty(&seconds) {
            config.sampling_interval =
                parse_interval_seconds(value).ok_or(ConfigError::IntervalOutOfRange)?;
        }
        let host = env_access::host_memory_enabled().map_err(unavailable)?;
        if let Some(value) = non_empty(&host) {
            config.host_memory_enabled = parse_switch(value).ok_or(ConfigError::InvalidSwitch)?;
        }
        config.validate()?;
        Ok(config)
    }
}

#[cfg(test)]
#[path = "../../tests/unit/plugin/config/tests.rs"]
mod tests;
