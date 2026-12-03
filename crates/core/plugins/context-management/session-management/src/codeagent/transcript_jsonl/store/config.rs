//! JSONL 后端的产品配置；写入节奏与批量上限由写引擎常量决定。

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

fn default_persistence_enabled() -> bool {
    true
}

/// `transcript-jsonl` 后端配置。
///
/// `config_home` 必填，`persistence_enabled` 缺省为 `true`。旧配置中的
/// `flush_interval` 与 `max_chunk_bytes` 被 serde 忽略；生产写队列始终使用固定常量。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JsonlStoreConfig {
    /// 所有转录的根目录：`{config_home}/projects/{sanitize(cwd)}/{sid}.jsonl`。
    pub config_home: PathBuf,
    /// `false` 时后端不写盘：`create_transcripts` 不建文件和目录，`append_entry` 拒绝写入。
    #[serde(default = "default_persistence_enabled")]
    pub persistence_enabled: bool,
}

impl JsonlStoreConfig {
    /// 以给定的 `config_home` 构造，持久化缺省启用。
    pub fn new(config_home: impl Into<PathBuf>) -> Self {
        Self {
            config_home: config_home.into(),
            persistence_enabled: true,
        }
    }
}
