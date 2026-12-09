//! `session-export` 组件：把会话指定修订的完整原始历史渲染为纯文本文件，并以不覆盖已有文件
//! 的方式发布到会话目录（AR-SE-45/46/47，AR-SESSION-EXPORT-011/012）。
//!
//! 导出只经 `transcript.read_events` 读取：按文件顺序取全部条目（保留回退死分支与压缩前历史），
//! 不走会话视图的链回溯，因此 resume / compact / 回退之后的早期消息不会丢失。消息计数采用
//! 原始记录里的消息条数；回执里的 `source_revision` 标明输出依据的修订。
//!
//! 尚未落地的外部依赖以 `TODO` 标注并留痕：
//!
//! TODO(design): 子代理转录的发现没有契约接口——转录契约不提供「列出会话全部代理转录」的
//! 能力，也还没有生产方写入代理转录；当前按主转录记录顶层的 `agentId` 标记逐个读取，缺失或
//! 不可读时在章节里写明状态（AR-SE-47 的附录在生产环境因此恒为 `[unavailable]`）。
//!
//! TODO(design): 引用清单的可用性恒为「未验证」——`tool-persist` / 附件服务的引用解析端口
//! 尚未接线，导出只列出引用的标识与名称。
//!
//! TODO(design): 转录读取接口一次返回全部记录，没有流式读取与背压；超长会话的导出受进程
//! 内存限制（正文本身是逐条写盘的）。
//!
//! TODO(design): 覆写的输出目录目前只校验「已存在的目录」，宿主文件端口
//! （`fs_contracts::FileSystemService`）的写权限与工作区授权尚未接线。

use std::path::PathBuf;
use std::sync::Arc;

use context_management_contracts::session::service::{SessionMetaService, SessionService};
use context_management_contracts::transcript::service::TranscriptService;
use context_management_contracts::transcript::{Revision, TranscriptError};
use core_contracts::{SessionId, WorkspaceId};

/// 导出版本选择。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportRevision {
    /// 导出读取时刻的最新已提交修订。
    Latest,
    /// 只导出修订号不大于该值的记录。
    Exact(Revision),
}

/// 导出请求。
#[derive(Debug, Clone)]
pub struct ExportRequest {
    pub session_id: SessionId,
    pub revision: ExportRevision,
    pub directory: Option<PathBuf>,
    pub workspace_id: Option<WorkspaceId>,
    pub filename: Option<String>,
    pub include_subagents: bool,
}

/// 导出回执。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportReceipt {
    pub file_path: PathBuf,
    pub filename: String,
    pub message_count: usize,
    pub byte_size: u64,
    pub source_revision: Revision,
}

/// 引用在导出时刻的可用性。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReferenceAvailability {
    Unverified,
}

/// 导出文本里列出的获准引用。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportReference {
    pub kind: String,
    pub reference_id: String,
    pub display_label: String,
    pub availability: ReferenceAvailability,
}

/// 导出失败的原因。
#[derive(Debug, thiserror::Error)]
pub enum ExportError {
    #[error("invalid export request: {0}")]
    InvalidInput(String),
    #[error("session not found or has no messages")]
    NotFound,
    #[error("export file already exists")]
    FileAlreadyExists(PathBuf),
    #[error("export cancelled")]
    Cancelled,
    #[error("transcript read failed")]
    Transcript(TranscriptError),
    #[error("export write failed: {0}")]
    Write(String),
}

mod export;
pub(crate) mod filename;
pub(crate) mod publish;
pub(crate) mod render;

/// 环境变量：真值时导出追加子代理转录（AR-SE-47）。
pub const ENV_EXPORT_SUBAGENTS: &str = "CODEAGENT3_EXPORT_SUBAGENTS";

/// 子代理附录开关：变量存在且值非空、不等于 `"0"`、不等于 `"false"` 时为真；读时生效。
pub fn subagents_enabled() -> bool {
    std::env::var(ENV_EXPORT_SUBAGENTS)
        .is_ok_and(|value| !value.is_empty() && value != "0" && value != "false")
}

/// 导出编排器：持有转录服务与可选的会话、元数据服务句柄，自身不保存业务状态。
pub struct SessionExport {
    transcript: Arc<TranscriptService>,
    sessions: Option<Arc<SessionService>>,
    metas: Option<Arc<SessionMetaService>>,
}

impl SessionExport {
    pub fn new(transcript: Arc<TranscriptService>) -> Self {
        Self {
            transcript,
            sessions: None,
            metas: None,
        }
    }

    /// 接入会话服务：已登记会话的输出目录取注册表里的工作目录。
    pub fn with_sessions(mut self, sessions: Arc<SessionService>) -> Self {
        self.sessions = Some(sessions);
        self
    }

    /// 接入元数据服务：缺省文件名取标题回退链的结果。
    pub fn with_metas(mut self, metas: Arc<SessionMetaService>) -> Self {
        self.metas = Some(metas);
        self
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/session_export/tests.rs"]
mod tests;
