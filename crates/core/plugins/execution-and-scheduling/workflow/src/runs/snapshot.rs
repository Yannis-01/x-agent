//! 运行快照与终态输出：整文件覆写，写入后原子替换。
//!
//! 快照是查询与判活的读取源，每次状态变化与固定间隔整文件刷新；输出文件每个
//! 运行只有一个，在运行进入终态时整体写一次。两者都先写临时文件再改名，避免
//! 读到写了一半的内容。

use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::workflow::runs::state::{RunState, RunStatus};

/// 写运行快照；覆盖旧内容。
pub fn write_snapshot(path: &Path, state: &RunState) -> std::io::Result<()> {
    write_atomic(path, state)
}

/// 读运行快照。
pub fn read_snapshot(path: &Path) -> std::io::Result<RunState> {
    let content = fs::read(path)?;
    serde_json::from_slice(&content).map_err(std::io::Error::other)
}

/// 一次运行的终态输出。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunOutput {
    /// 运行标识。
    pub run_id: String,
    /// 工作流名称。
    pub name: String,
    /// 终态。
    pub status: RunStatus,
    /// 脚本返回值的终态快照。
    pub result: Option<serde_json::Value>,
    /// 失败原因；成功或中止时为 `None`。
    pub error: Option<String>,
    /// 脚本 `log()` 追加的日志。
    #[serde(default)]
    pub logs: Vec<String>,
}

/// 写终态输出；每个运行一个文件，整体覆写。
pub fn write_output(path: &Path, output: &RunOutput) -> std::io::Result<()> {
    write_atomic(path, output)
}

/// 先写同目录临时文件，再改名替换目标文件。
fn write_atomic<T: Serialize>(path: &Path, value: &T) -> std::io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let temporary = path.with_extension("tmp");
    let content = serde_json::to_vec(value).map_err(std::io::Error::other)?;
    fs::write(&temporary, content)?;
    fs::rename(&temporary, path)
}
