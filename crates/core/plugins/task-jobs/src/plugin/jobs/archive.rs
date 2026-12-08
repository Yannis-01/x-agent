//! 运行归档：任务登记时写入、结算或移除时撤销。
//!
//! 归档只保存恢复可读记录所需的元数据，不含取消闭包与执行资源。进程正常退出时
//! 注册表会撤销全部归档；崩溃后遗留的归档即恢复候选。

use serde::{Deserialize, Serialize};
use std::{fs, path::PathBuf};
use task_jobs_contracts::{JobId, JobKind, RecoveryErrorType, Terminal};

/// 归档里的工具调用标识；只保留事件投影所需项。
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct ToolCall {
    pub tool_use_id: String,
    pub agent_type: Option<String>,
    pub task_type: Option<String>,
    pub workflow_name: Option<String>,
    pub prompt: Option<String>,
    pub run_id: Option<String>,
}

/// 归档里保存的终态。
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) enum StoredTerminal {
    Completed,
    Failed,
    /// 因可重试的错误中断。
    Interrupted(RecoveryErrorType),
}

impl From<Terminal> for StoredTerminal {
    fn from(value: Terminal) -> Self {
        match value {
            Terminal::Completed => Self::Completed,
            Terminal::Failed => Self::Failed,
            Terminal::Interrupted(kind) => Self::Interrupted(kind),
        }
    }
}

/// 一个任务的归档条目。
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct ArchiveEntry {
    pub id: JobId,
    pub kind: JobKind,
    pub label: String,
    pub owner: String,
    pub parent_session_id: Option<String>,
    pub tool_call: Option<ToolCall>,
    /// 结算时写入；`None` 表示进程退出时任务尚未结算，按进程崩溃处理。
    pub terminal: Option<StoredTerminal>,
    pub summary: Option<String>,
    pub output_file: Option<PathBuf>,
    pub truncated: bool,
    pub started_at: i64,
}

/// 归档的写入与撤销。文件系统是唯一存储，不另设内存索引。
pub(super) struct Archive {
    root: PathBuf,
}

impl Archive {
    pub(super) fn new(root: PathBuf) -> Self {
        Self { root }
    }

    fn path(&self, id: &JobId) -> PathBuf {
        self.root.join(format!("{}.json", id.as_str()))
    }

    /// 写入归档；失败不影响登记，只让该任务在崩溃后不可恢复。
    pub(super) fn write(&self, entry: &ArchiveEntry) {
        if fs::create_dir_all(&self.root).is_err() {
            return;
        }
        let Ok(json) = serde_json::to_vec(entry) else {
            return;
        };
        let path = self.path(&entry.id);
        let tmp = self.root.join(format!("{}.tmp", entry.id.as_str()));
        if fs::write(&tmp, json)
            .and_then(|()| fs::rename(&tmp, &path))
            .is_err()
        {
            let _ = fs::remove_file(&tmp);
        }
    }

    /// 撤销归档；已撤销时静默。
    pub(super) fn remove(&self, id: &JobId) {
        let _ = fs::remove_file(self.path(id));
    }

    /// 全部遗留归档；单个文件损坏时跳过。
    pub(super) fn load_all(&self) -> Vec<ArchiveEntry> {
        let Ok(entries) = fs::read_dir(&self.root) else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
            .filter_map(|entry| {
                let json = fs::read(entry.path()).ok()?;
                serde_json::from_slice::<ArchiveEntry>(&json).ok()
            })
            .collect()
    }
}
