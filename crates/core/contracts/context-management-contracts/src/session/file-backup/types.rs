//! file-backup 的数据结构与错误类型。

use crate::CheckpointId;
use crate::session::MessageId;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;

pub const FILE_BACKUP_SERVICE_KEY: &str = "file";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FileEffectPayload {
    pub file_path: PathBuf,
    /// 文件备份引用，以 {hash}@v{n} 标识。
    pub backup_file_name: String,
    /// SQLite 变更记录主键；用于回退成功后把该记录标记为已回退。
    ///
    /// 旧数据（来自内存或历史载荷）缺省为 `None`，回退仍按路径与备份名执行。
    #[serde(default)]
    pub record_id: Option<i64>,
    /// 该次编辑是否**创建**了文件（编辑前文件不存在）。
    ///
    /// 为 `true` 时回退是「删除该文件」而不是「写回备份」：备份内容是空文件，
    /// 写回空内容会留下一个空文件而不是回到编辑前的状态。旧载荷缺省 `false`
    /// （按写回处理），因此兼容历史数据。
    #[serde(default)]
    pub created: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FileHistoryBackup {
    pub backup_file_name: String,
    pub version: u32,
    pub backup_time: String,
}

#[derive(Clone, Debug)]
pub struct FileHistorySnapshot {
    pub message_id: MessageId,
    pub tracked_file_backups: HashMap<PathBuf, FileHistoryBackup>,
    pub timestamp: String,
    pub checkpoint_id: Option<CheckpointId>,
    pub checkpoint_reason: Option<String>,
    pub checkpoint_label: Option<String>,
    pub checkpoint_step_id: Option<String>,
    pub step_index: Option<u32>,
    pub conversation_cut_message_id: Option<MessageId>,
    pub read_history: HashMap<PathBuf, u64>,
}

#[derive(Clone, Debug, Default)]
pub struct FileHistoryState {
    pub snapshots: Vec<FileHistorySnapshot>,
    pub tracked_files: Vec<PathBuf>,
    pub snapshot_sequence: u32,
    pub read_history: HashMap<PathBuf, u64>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DiffStats {
    pub files_changed: Vec<PathBuf>,
    pub insertions: u32,
    pub deletions: u32,
}

#[derive(Clone, Debug)]
pub enum FileHistoryError {
    Io(String),
    OriginFileChanged,
    SessionNotFound,
}

#[derive(Clone, Debug)]
pub struct SessionFile {
    pub file_path: PathBuf,
    pub size: u64,
    pub last_read_at: u64,
}

#[derive(Clone, Debug)]
pub struct TurnDiff {
    pub summary: TurnDiffSummary,
    pub files: Vec<TurnDiffFile>,
}

#[derive(Clone, Debug)]
pub struct TurnDiffSummary {
    pub turn_index: usize,
    pub message_id: MessageId,
    pub user_prompt_preview: String,
    pub timestamp: String,
    pub stats: DiffStats,
}

#[derive(Clone, Debug)]
pub struct TurnDiffFile {
    pub file_path: PathBuf,
    pub insertions: u32,
    pub deletions: u32,
    pub is_new_file: bool,
    pub hunks: Vec<DiffHunk>,
}

#[derive(Clone, Debug)]
pub struct DiffHunk {
    pub old_start: u32,
    pub old_line_count: u32,
    pub new_start: u32,
    pub new_line_count: u32,
    pub lines: Vec<String>,
}
