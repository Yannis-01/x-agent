//! compact-prepare 的配置：全部从进程环境变量读取，每次判定时重读。

use std::time::Duration;

/// 预备压缩总开关，须显式开启。
const ENV_ENABLED: &str = "CODEAGENT3_PREPARED_COMPACTION";
/// 强制关闭开关，优先级最高。
const ENV_DISABLE: &str = "DISABLE_PREPARED_COMPACTION";
/// 预备档位比例，取值范围 (0, 0.95]。
const ENV_RATIO: &str = "CODEAGENT3_PREPARED_COMPACTION_RATIO";
/// 预备摘要存活时长（毫秒）。
const ENV_TTL: &str = "CODEAGENT3_PREPARED_COMPACTION_TTL_MS";
/// 生成失败后的冷却时长（毫秒）。
const ENV_COOLDOWN: &str = "CODEAGENT3_PREPARED_COMPACTION_COOLDOWN_MS";
/// 单次生成超时（毫秒），也是等待在途生成的上限。
const ENV_TIMEOUT: &str = "CODEAGENT3_PREPARED_COMPACTION_TIMEOUT_MS";
/// 同时跟踪的会话数上限。
const ENV_MAX_SCOPES: &str = "CODEAGENT3_PREPARED_COMPACTION_MAX_SCOPES";
/// 同时进行的生成任务数上限。
const ENV_MAX_CONCURRENT: &str = "CODEAGENT3_PREPARED_COMPACTION_MAX_CONCURRENT";
/// 前缀最小 token 数。
const ENV_MIN_PREFIX_TOKENS: &str = "CODEAGENT3_PREPARED_COMPACTION_MIN_PREFIX_TOKENS";

/// 预备档位比例的默认值与上限。
const DEFAULT_RATIO: f64 = 0.75;
const MAX_RATIO: f64 = 0.95;

/// 预备功能的配置项与默认值。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PrepareConfig {
    /// 预备压缩总开关：显式开启且强制关闭开关未设置时为真。
    pub enabled: bool,
    /// 预备档位比例：当前 token 数达到「自动压缩阈值 × 比例」时预生成。
    pub ratio: f64,
    /// 预备摘要存活时长。
    pub ttl: Duration,
    /// 生成失败后的冷却时长。
    pub cooldown: Duration,
    /// 单次生成超时，也是等待在途生成的上限。
    pub timeout: Duration,
    /// 同时跟踪的会话数上限。
    pub max_scopes: usize,
    /// 同时进行的生成任务数上限。
    pub max_concurrent: usize,
    /// 前缀最小 token 数。
    pub min_prefix_tokens: u64,
}

impl PrepareConfig {
    /// 从进程环境读取配置：数值类变量解析失败或超出取值范围时回退默认值。
    pub(crate) fn from_env() -> Self {
        Self {
            enabled: env_flag(ENV_ENABLED) && !env_flag(ENV_DISABLE),
            ratio: env_ratio(ENV_RATIO),
            ttl: env_duration(ENV_TTL, 7_200_000),
            cooldown: env_duration(ENV_COOLDOWN, 60_000),
            timeout: env_duration(ENV_TIMEOUT, 120_000),
            max_scopes: env_usize(ENV_MAX_SCOPES, 32),
            max_concurrent: env_usize(ENV_MAX_CONCURRENT, 1),
            min_prefix_tokens: env_positive(ENV_MIN_PREFIX_TOKENS, 20_000),
        }
    }
}

fn env_flag(name: &str) -> bool {
    crate::env_access::ENVIRONMENT
        .var(name)
        .is_ok_and(|value| !value.is_empty() && value != "0" && value != "false")
}

/// 比例须落在 (0, 0.95] 内；越界或无法解析时回退默认值 0.75。
fn env_ratio(name: &str) -> f64 {
    crate::env_access::ENVIRONMENT
        .var(name)
        .ok()
        .and_then(|value| value.trim().parse::<f64>().ok())
        .filter(|value| value.is_finite() && *value > 0.0 && *value <= MAX_RATIO)
        .unwrap_or(DEFAULT_RATIO)
}

fn env_duration(name: &str, default_ms: u64) -> Duration {
    Duration::from_millis(env_positive(name, default_ms))
}

fn env_positive(name: &str, default: u64) -> u64 {
    crate::env_access::ENVIRONMENT
        .var(name)
        .ok()
        .and_then(|value| value.trim().parse().ok())
        .filter(|value| *value > 0)
        .unwrap_or(default)
}

fn env_usize(name: &str, default: usize) -> usize {
    crate::env_access::ENVIRONMENT
        .var(name)
        .ok()
        .and_then(|value| value.trim().parse().ok())
        .filter(|value| *value > 0)
        .unwrap_or(default)
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/compact_prepare/config.rs"]
mod tests;
