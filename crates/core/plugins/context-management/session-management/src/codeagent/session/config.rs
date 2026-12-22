//! `session` 插件的配置：配置根目录。

use super::message_store::DEFAULT_SWAP_RAM_BUDGET_BYTES;
use core_contracts::SessionId;
use std::path::{Path, PathBuf};

/// 日志 target。
const LOG_TARGET: &str = "codeagent_session";

/// 用户主目录下默认的配置根目录名。
const CONFIG_HOME_DIR_NAME: &str = ".codeagent-config";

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
    agent_telemetry::event!(Warn, "session_config_home_unavailable");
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

/// `session` 插件运行配置。
#[derive(Debug, Clone)]
pub struct SessionConfig {
    /// 配置根目录，`projects/` 与会话数据都挂在它之下。
    pub config_home: PathBuf,
    /// 品牌名。
    pub brand: String,
}

impl SessionConfig {
    /// 所有会话 swap 目录的根：`{config_home}/swap`。
    pub fn swap_root(&self) -> PathBuf {
        self.config_home.join("swap")
    }

    /// 每会话 swap 页目录：`{config_home}/swap/{session_id}`。
    pub fn swap_dir(&self, session_id: &SessionId) -> PathBuf {
        self.swap_root().join(session_id.as_str())
    }

    /// 每会话 mmap 段缓存预算（默认 32MiB）。
    pub fn swap_ram_budget(&self) -> usize {
        DEFAULT_SWAP_RAM_BUDGET_BYTES
    }

    /// 从进程环境读取配置。
    pub fn from_env() -> Self {
        Self {
            config_home: config_home(),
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
