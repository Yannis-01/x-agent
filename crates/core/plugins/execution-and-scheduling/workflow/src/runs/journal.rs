//! 运行归档：追加写的事件流，是续跑与审计的事实源。
//!
//! 每条事件一行 JSON，只追加、不重写；读取方按行解析，遇到空行跳过。归档不
//! 承载大块内容（提示词、模型输出、文件内容），只记状态与标识。

use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::workflow::runs::state::RunStatus;

/// 运行归档里的一行事件。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum JournalEvent {
    /// 运行登记成功。
    RunStarted {
        /// 运行标识。
        run_id: String,
        /// 工作流名称。
        name: String,
    },
    /// 代理进入排队。
    AgentQueued {
        /// 代理标识。
        agent_id: String,
        /// 脚本里的稳定标识。
        key: Option<String>,
        /// 展示名。
        label: String,
    },
    /// 代理取得许可并开始执行。
    AgentStarted {
        /// 代理标识。
        agent_id: String,
    },
    /// 代理正常结束。
    AgentCompleted {
        /// 代理标识。
        agent_id: String,
    },
    /// 代理失败。
    AgentFailed {
        /// 代理标识。
        agent_id: String,
        /// 固定失败说明，不含提示词或输出。
        error: String,
    },
    /// 代理被跳过。
    AgentSkipped {
        /// 代理标识。
        agent_id: String,
    },
    /// 代理成功完成；携带续跑所需的指纹与结果。
    AgentSucceeded {
        /// 代理标识。
        agent_id: String,
        /// 派发提示词。
        prompt: String,
        /// 派发选项的规范化 JSON。
        options_json: String,
        /// 运行入参的 JSON 文本。
        run_args_json: String,
        /// 成功返回值。
        result: serde_json::Value,
        /// 是否为续跑复用。
        reused: bool,
    },
    /// 运行日志（脚本 `log()`）。
    Log {
        /// 固定日志正文。
        message: String,
    },
    /// 阶段进入。
    PhaseEntered {
        /// 阶段标题。
        title: String,
    },
    /// 阶段完成。
    PhaseCompleted {
        /// 阶段标题。
        title: String,
    },
    /// 运行收敛到终态。
    RunFinished {
        /// 终态。
        status: RunStatus,
    },
}

/// 把一条事件追加到归档；文件或父目录不存在时创建。
pub fn append(path: &Path, event: &JournalEvent) -> std::io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    let line = serde_json::to_string(event).map_err(std::io::Error::other)?;
    file.write_all(line.as_bytes())?;
    file.write_all(b"\n")?;
    file.flush()
}

/// 读回归档里的全部事件；空行跳过。
pub fn read(path: &Path) -> std::io::Result<Vec<JournalEvent>> {
    let file = fs::File::open(path)?;
    let reader = BufReader::new(file);
    let mut events = Vec::new();
    for line in reader.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let event = serde_json::from_str(&line).map_err(std::io::Error::other)?;
        events.push(event);
    }
    Ok(events)
}
