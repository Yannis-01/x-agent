//! `session` 插件的配置：配置根目录、空闲回收阈值与扫描周期。

use std::path::{Path, PathBuf};
use std::time::Duration;

/// 日志 target。
const LOG_TARGET: &str = "codeagent_session";

/// 用户主目录下默认的配置根目录名。
const CONFIG_HOME_DIR_NAME: &str = ".codeagent-config";

/// 空闲扫描周期（毫秒）。
pub const SESSION_ACTIVITY_INTERVAL_MS: u64 = 30_000;
/// 默认空闲回收阈值（毫秒）。
pub const DEFAULT_IDLE_TIMEOUT_MS: u64 = 30_000;
/// 空闲回收阈值下界（毫秒）。
pub const MIN_IDLE_TIMEOUT_MS: u64 = 1_000;
/// 空闲回收阈值上界（毫秒），即 24 小时。
pub const MAX_IDLE_TIMEOUT_MS: u64 = 86_400_000;
/// 覆盖空闲回收阈值的环境变量。
pub const ENV_IDLE_TIMEOUT: &str = "CODEAGENT3_SESSION_IDLE_TIMEOUT_MS";
/// 覆盖配置根目录的环境变量。
pub const ENV_CONFIG_HOME: &str = "CODEAGENT_CONFIG_HOME";
/// 默认品牌名，即跨项目恢复命令中的 CLI 命令名。
pub const DEFAULT_BRAND: &str = "codeagent";

/// 解析配置根目录：环境变量 [`ENV_CONFIG_HOME`] 优先；否则取用户主目录下的
/// `.codeagent-config`；主目录也取不到时回退当前工作目录并记录 warn。
pub fn config_home() -> PathBuf {
    if let Some(dir) = std::env::var_os(ENV_CONFIG_HOME) {
        return PathBuf::from(dir);
    }
    let home_key = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    if let Some(home) = std::env::var_os(home_key) {
        return PathBuf::from(home).join(CONFIG_HOME_DIR_NAME);
    }
    tracing::warn!(
        target: LOG_TARGET,
        fallback = "current_dir",
        "session_config_home_unavailable"
    );
    std::env::current_dir().unwrap_or_default()
}

/// 把工作目录净化成单段目录名：保留 `[A-Za-z0-9_-]`，其余字节一律替换为 `-`。
///
/// 盘符冒号、路径分隔符与 `..` 都不会原样保留，结果既不会产生子目录也不会越界；
/// 空路径返回 `"-"`，避免空目录名。与 transcript-jsonl 分支同规则。
pub fn sanitize_path(path: &Path) -> String {
    let mut sanitized: String = path
        .to_string_lossy()
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-') {
                char::from(byte)
            } else {
                '-'
            }
        })
        .collect();
    if sanitized.is_empty() {
        sanitized.push('-');
    }
    sanitized
}

/// 解析空闲回收阈值：只有落在 `[MIN_IDLE_TIMEOUT_MS, MAX_IDLE_TIMEOUT_MS]` 内的
/// 整数才生效；缺省、非法或越界一律回退 [`DEFAULT_IDLE_TIMEOUT_MS`]。
pub fn parse_idle_timeout_ms(raw: Option<&str>) -> Duration {
    raw.and_then(|raw| raw.parse::<u64>().ok())
        .filter(|ms| (MIN_IDLE_TIMEOUT_MS..=MAX_IDLE_TIMEOUT_MS).contains(ms))
        .map_or(
            Duration::from_millis(DEFAULT_IDLE_TIMEOUT_MS),
            Duration::from_millis,
        )
}

/// `session` 插件运行配置。
#[derive(Debug, Clone)]
pub struct SessionConfig {
    /// 配置根目录，`projects/` 与会话数据都挂在它之下。
    pub config_home: PathBuf,
    /// 会话无租约持续多久后可被空闲回收。
    pub idle_timeout: Duration,
    /// 空闲扫描周期。
    pub sweep_interval: Duration,
    /// 品牌名。
    pub brand: String,
}

impl SessionConfig {
    /// 从进程环境读取配置。
    pub fn from_env() -> Self {
        Self {
            config_home: config_home(),
            idle_timeout: parse_idle_timeout_ms(std::env::var(ENV_IDLE_TIMEOUT).ok().as_deref()),
            sweep_interval: Duration::from_millis(SESSION_ACTIVITY_INTERVAL_MS),
            brand: DEFAULT_BRAND.to_owned(),
        }
    }

    /// 工作目录对应的项目目录：`{config_home}/projects/{sanitize_path(cwd)}`。
    pub fn session_project_dir(&self, cwd: &Path) -> PathBuf {
        self.config_home.join("projects").join(sanitize_path(cwd))
    }
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self::from_env()
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/session/config/tests.rs"]
mod tests;
