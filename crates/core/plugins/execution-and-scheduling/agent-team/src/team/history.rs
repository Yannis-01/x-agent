//! 团队任务历史：每轮结算追加一条 JSONL，按全局保留期清理。
//!
//! 历史只记录任务事实（团队、成员、任务、提交、起止与结果），不写提示词、工具入参/输出或
//! 模型响应。写入失败只 WARN，不影响结算；清理失败跳过本轮。

use std::sync::Arc;

use agent_team_contracts::AgentTeamError;
use chrono::{DateTime, Utc};
use core_contracts::CancellationToken;
use fs_contracts::{FileSystemService, FsError, FsTarget, FsWriteIntent};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use super::types::TeamPaths;

/// 一轮工作的终态。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskHistoryOutcome {
    /// 正常完成。
    Completed,
    /// 执行失败。
    Failed,
    /// 被停止或中止。
    Stopped,
}

/// 历史文件里的一行。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct TaskHistoryRecord {
    /// 团队名。
    pub team_name: String,
    /// 成员名。
    pub member_name: String,
    /// 本轮登记的任务编号；未登记时为 `None`。
    pub task_id: Option<String>,
    /// 本轮提交标识。
    pub submission_id: String,
    /// 本轮开始时间。
    pub started_at: DateTime<Utc>,
    /// 本轮结束时间。
    pub finished_at: DateTime<Utc>,
    /// 本轮终态。
    pub outcome: TaskHistoryOutcome,
}

/// 任务历史层：读写 `{team}/task_history.jsonl`。
pub struct TaskHistoryLayer {
    /// 文件系统服务。
    fs: Arc<FileSystemService>,
    /// 团队目录布局。
    paths: TeamPaths,
    /// 代次取消信号。
    signal: CancellationToken,
    /// 读改写串行化；历史文件没有追加原语。
    write: Mutex<()>,
}

impl TaskHistoryLayer {
    /// 用文件系统服务、目录布局与取消信号构造历史层。
    pub fn new(fs: Arc<FileSystemService>, paths: TeamPaths, signal: CancellationToken) -> Self {
        Self {
            fs,
            paths,
            signal,
            write: Mutex::new(()),
        }
    }

    /// 追加一条历史；文件不存在时创建。
    pub async fn record(&self, record: &TaskHistoryRecord) -> Result<(), AgentTeamError> {
        let _guard = self.write.lock().await;
        let target = self
            .fs
            .resolve(
                &self.paths.task_history_path(&record.team_name),
                None,
                &self.signal,
            )
            .await
            .map_err(history_error)?;
        let mut text = self.read_text(&target).await?.unwrap_or_default();
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        let line = serde_json::to_string(record).map_err(|_| AgentTeamError::Archive {
            detail: "task history could not be serialized".to_owned(),
        })?;
        text.push_str(&line);
        text.push('\n');
        self.fs
            .write_text(&target, &text, FsWriteIntent::Unconditional, &self.signal)
            .await
            .map_err(history_error)?;
        Ok(())
    }

    /// 删除 `finished_at` 早于 `cutoff` 的记录；文件不存在时跳过。
    pub async fn prune(
        &self,
        team_name: &str,
        cutoff: DateTime<Utc>,
    ) -> Result<(), AgentTeamError> {
        let _guard = self.write.lock().await;
        let target = self
            .fs
            .resolve(&self.paths.task_history_path(team_name), None, &self.signal)
            .await
            .map_err(history_error)?;
        let Some(text) = self.read_text(&target).await? else {
            return Ok(());
        };
        let mut kept = String::new();
        let mut changed = false;
        for line in text.lines().filter(|line| !line.trim().is_empty()) {
            let record: TaskHistoryRecord =
                serde_json::from_str(line).map_err(|_| AgentTeamError::Archive {
                    detail: "task history could not be parsed".to_owned(),
                })?;
            if record.finished_at >= cutoff {
                kept.push_str(line);
                kept.push('\n');
            } else {
                changed = true;
            }
        }
        if changed {
            self.fs
                .write_text(&target, &kept, FsWriteIntent::Unconditional, &self.signal)
                .await
                .map_err(history_error)?;
        }
        Ok(())
    }

    /// 读取一个团队的全部历史；文件不存在时返回空列表。
    pub async fn read(&self, team_name: &str) -> Result<Vec<TaskHistoryRecord>, AgentTeamError> {
        let target = self
            .fs
            .resolve(&self.paths.task_history_path(team_name), None, &self.signal)
            .await
            .map_err(history_error)?;
        let Some(text) = self.read_text(&target).await? else {
            return Ok(Vec::new());
        };
        text.lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| {
                serde_json::from_str(line).map_err(|_| AgentTeamError::Archive {
                    detail: "task history could not be parsed".to_owned(),
                })
            })
            .collect()
    }

    /// 读文件；不存在时返回 `None`。其他读失败按档案错误上报。
    async fn read_text(&self, target: &FsTarget) -> Result<Option<String>, AgentTeamError> {
        match self.fs.stat(target, &self.signal).await {
            Ok(None) => Ok(None),
            Ok(Some(_)) => self
                .fs
                .read_text(target, &self.signal)
                .await
                .map(|read| Some(read.text))
                .map_err(history_error),
            Err(error) => Err(history_error(error)),
        }
    }
}

/// 把 fs 失败压成路径无关的档案错误。
fn history_error(error: FsError) -> AgentTeamError {
    AgentTeamError::Archive {
        detail: error.code.as_str().to_owned(),
    }
}
