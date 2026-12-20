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
//! TODO(design): 转录读取接口一次返回全部记录，没有流式读取与背压；超长会话的导出受进程
//! 内存限制（正文本身是逐条写盘的）。
//!
//! 引用可用性的三态判定（[`ReferenceAvailability`]）是**设计外能力**（用户点名新增，见
//! [`reference`]）：设计只定义「逐条渲染消息 → 可选追加子代理转录 → `wx` 防覆盖」
//! （AR-SE-45/46/47），没有引用清单与可用性概念。导出主流程仍以 AR-SE-45/46/47 为准，本能力
//! 只在引用清单的一行上体现，不改正文结构与渲染格式。
//!
//! NOTE(设计未定义)：设计只要求 `wx` 防覆盖（AR-SE-46），无目录授权语义。`directory` 按设计是
//! 「工作目录覆写（可选；兼作导出文件输出目录）」，导出只做目录存在性预检，不做工作区范围或
//! 写权限校验。

use std::path::PathBuf;
use std::sync::Arc;

use context_management_contracts::session::service::{SessionMetaService, SessionService};
use context_management_contracts::transcript::service::TranscriptService;
use context_management_contracts::transcript::{Revision, TranscriptError};
use core_contracts::{SessionId, WorkspaceId};

/// 日志 target。
pub(crate) const LOG_TARGET: &str = "codeagent_session_export";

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
    /// 要导出的会话。
    pub session_id: SessionId,
    /// 导出所依据的修订：最新已提交修订，或一个固定的修订上限。
    pub revision: ExportRevision,
    /// 覆盖的输出目录，必须已经存在；为 `None` 时取会话注册表里的工作目录，
    /// 未登记的会话取 init 条目记录的目录。
    pub directory: Option<PathBuf>,
    /// 指定时，会话必须记录为属于该工作区，否则按未找到处理。
    pub workspace_id: Option<WorkspaceId>,
    /// 显式文件名：必须是纯文件名，缺少 `.txt` 后缀时补上；为 `None` 时取会话标题。
    pub filename: Option<String>,
    /// 是否在正文之后追加子代理转录章节。
    pub include_subagents: bool,
}

/// 导出回执。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportReceipt {
    /// 已发布文件的路径：输出目录拼接文件名。
    pub file_path: PathBuf,
    /// 实际使用的文件名，含 `.txt` 后缀。
    pub filename: String,
    /// 写入正文的消息条数，不含子代理附录。
    pub message_count: usize,
    /// 文件大小，单位为字节。
    pub byte_size: u64,
    /// 输出所依据的原始历史里最后一条记录的修订号。
    pub source_revision: Revision,
}

/// 引用在导出时刻的可用性（**设计外能力**，用户点名新增）。
///
/// 设计只定义逐条渲染消息、可选子代理转录与 `wx` 防覆盖（AR-SE-45/46/47），没有引用可用性
/// 概念；本枚举的判定数据源只有 `session_media`，判定规则见 [`reference`]。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReferenceAvailability {
    /// 引用指向的媒体仍在：`session-media://` 的媒体文件可读，或该会话仍登记着这份内容摘要。
    Present,
    /// 引用已经不可用：媒体 URI 的文件已被移除，或该会话没有这份内容摘要的可用媒体。
    Missing,
    /// 无法判定：远程地址、本机路径、块序号，或查询渠道缺席/失败。导出不联网，也不猜成缺失。
    Unverified,
}

impl ReferenceAvailability {
    /// 写进导出正文的标注文本。
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Present => "present",
            Self::Missing => "missing",
            Self::Unverified => "unverified",
        }
    }
}

/// 导出文本里列出的获准引用。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportReference {
    /// 引用类型，目前只有 `attachment`。
    pub kind: String,
    /// 引用标识：附件的 `url` / `id` / `digest` / `path`，都缺失时为该消息里的块序号。
    pub reference_id: String,
    /// 显示名称：附件的 `name` / `filename` / `title`，都缺失时为引用标识。
    pub display_label: String,
    /// 导出时刻的可用性。
    pub availability: ReferenceAvailability,
}

/// 导出失败的原因。
#[derive(Debug, thiserror::Error)]
pub enum ExportError {
    /// 显式文件名或输出目录不合法。
    #[error("invalid export request: {0}")]
    InvalidInput(String),
    /// 会话不存在、没有转录、没有消息，或不属于请求的工作区。
    #[error("session not found or has no messages")]
    NotFound,
    /// 目标文件已存在；导出不覆盖已有文件。
    #[error("export file already exists")]
    FileAlreadyExists(PathBuf),
    /// 收到取消信号，导出中止。
    #[error("export cancelled")]
    Cancelled,
    /// 转录读取失败。
    #[error("transcript read failed")]
    Transcript(TranscriptError),
    /// 暂存或发布时的写入失败。
    #[error("export write failed: {0}")]
    Write(String),
}

mod export;
pub(crate) mod filename;
pub(crate) mod publish;
pub(crate) mod reference;
pub(crate) mod render;

pub use reference::{ManagedReferences, ReferenceProbe};

/// 环境变量：真值时导出追加子代理转录（AR-SE-47）。
pub const ENV_EXPORT_SUBAGENTS: &str = "CODEAGENT3_EXPORT_SUBAGENTS";

/// 子代理附录开关：变量存在且值非空、不等于 `"0"`、不等于 `"false"` 时为真；读时生效。
pub fn subagents_enabled() -> bool {
    crate::env_access::ENVIRONMENT
        .var(ENV_EXPORT_SUBAGENTS)
        .is_ok_and(|value| !value.is_empty() && value != "0" && value != "false")
}

/// 导出编排器：持有转录服务与可选的会话、元数据服务句柄，自身不保存业务状态。
pub struct SessionExport {
    transcript: Arc<TranscriptService>,
    sessions: Option<Arc<SessionService>>,
    metas: Option<Arc<SessionMetaService>>,
    references: Option<Arc<dyn ReferenceProbe>>,
}

impl SessionExport {
    /// 以转录服务句柄创建导出器；会话与元数据服务随后用 [`SessionExport::with_sessions`] 和
    /// [`SessionExport::with_metas`] 接入。
    pub fn new(transcript: Arc<TranscriptService>) -> Self {
        Self {
            transcript,
            sessions: None,
            metas: None,
            references: None,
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

    /// 接入引用可用性判定端口；缺席时引用一律标为未验证。
    pub fn with_references(mut self, references: Arc<dyn ReferenceProbe>) -> Self {
        self.references = Some(references);
        self
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/session_export/tests.rs"]
mod tests;
