//! session-meta 的配置：配置根目录与元数据库文件位置。

use std::path::PathBuf;

use crate::codeagent::session::config::config_home;

/// 元数据库文件名。
const SESSION_META_DB_FILE: &str = "session_meta.db";

/// `session-meta` 的运行配置。
#[derive(Clone, Debug, Default)]
pub struct SessionMetaConfig {
    /// 配置根目录；`None` 时取进程环境解析出的目录。
    pub config_home: Option<PathBuf>,
    /// 直接指定元数据库文件；优先于 `config_home`。
    pub db_path: Option<PathBuf>,
}

impl SessionMetaConfig {
    /// 从进程环境读取配置。
    pub fn from_env() -> Self {
        Self {
            config_home: Some(config_home()),
            db_path: None,
        }
    }

    /// 解析元数据库文件：显式 `db_path` 优先，否则 `{config_home}/session_meta.db`。
    pub fn resolve_db_path(&self) -> PathBuf {
        if let Some(path) = &self.db_path {
            return path.clone();
        }
        self.config_home
            .clone()
            .unwrap_or_else(config_home)
            .join(SESSION_META_DB_FILE)
    }
}
