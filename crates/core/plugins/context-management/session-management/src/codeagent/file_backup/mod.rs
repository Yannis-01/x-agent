//! `file-backup` 插件业务：`PostToolUse` / `tool.execute.result` 识别 `Edit`/`Write`、
//! `{hash}@v{n}` 备份、SQLite 文件历史、回退与文件视图查询。
//!
//! - [`FileBackup`]：业务实现，同时满足 `FileBackupApi` 与 `BackupService`
//!   （回退 / 检查点 / 恢复钩子），并对外提供 [`FileBackup::on_post_tool_use`] 与
//!   [`FileBackup::on_tool_result`]。
//! - [`ToolCompletion`]：两条事件来源共用的归一化工具输入（含 `(session, tool_use)` 去重键）。
//! - [`FileBackupConfig`]：插件配置（文件历史数据库路径、备份根目录）。
//! - [`FileHistoryStore`]：`file_history_changes` / `file_history_reads` 两张表的 SQLite 存储。
//! - [`file_history_enabled`]：`file_history_enabled` 判定链（环境变量 + ACP 权限模式）。
//! - [`changes_for`] / [`diff_stats`]：逐行 diff（增删统计 + hunk）与回退报告用的统计。
//!
//! 事件发布经 [`FileBackupEvents`] 端口完成，Cordis 适配层负责把端口映射到 `file-history/updated`。
//!
//! # 未实现（TODO）
//!
//! 以下设计点尚未接入，均在对应代码处标注 `TODO(file-backup)`：
//! - `MultiEdit` 等多替换工具的旧内容还原；
//! - `file_history_enabled` 判定链末端接 GlobalConfig `fileCheckpointingEnabled`；
//! - CLI `--rewind-files` 纯文件回滚入口；
//! - 超大文件（逐行 LCS 超上限）的精确 hunk。

mod backup_files;
mod events;
mod file_backup;
mod message_diff;
mod store;

pub use backup_files::{
    Changes, FILE_HISTORY_DIR_ENV, Hunk, backup_file_name, backup_hash, backup_root,
    backup_version, changes_for, content_hash, diff_stats, epoch_ms_to_iso8601, io_message,
    now_epoch_ms, now_iso8601, parse_changes, session_backup_dir,
};
pub use events::{FileBackupEvents, NoopFileBackupEvents};
pub use file_backup::{
    FILE_HISTORY_DB_ENV, FileBackup, FileBackupConfig, ToolCompletion, file_history_enabled,
};
pub(crate) use message_diff::MessageDiffFile;
pub use store::{
    FILE_HISTORY_SCHEMA, FILE_HISTORY_TOOL_USE_INDEX, FileHistoryStore, MISSING_MESSAGE_INDEX,
    NewChange, ReadEntry, StoredChange,
};
