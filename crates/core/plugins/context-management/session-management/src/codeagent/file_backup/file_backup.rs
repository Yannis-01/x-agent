//! 文件编辑跟踪、`{hash}@v{n}` 备份、回退与文件视图查询。
//!
//! 编辑事实有两条来源，字段一致并汇入同一条落库路径：
//!
//! - hook-management 的 `PostToolUse` 事件：`ExecuteCodeAgentHookRequest.input` 带着 `tool_name` /
//!   `tool_input` / `tool_use_id`（[`FileBackup::on_post_tool_use`]）；
//! - 工具运行时的 `tool.execute.result` 事件：`ToolResultNotice.result` 的调用名、调用 ID 与生效
//!   参数（[`FileBackup::on_tool_result`]）。真实运行时工具结果走这条路，`PostToolUse` 当前还没有
//!   发布方。
//!
//! `tool.execute.result` 路径以工具运行时确认的文件变更为准：工具在写入成功后上报改了哪个
//! 文件，这里不按工具名识别，所以 `Write`、`Edit`、`NotebookEdit` 以及今后其他会改文件的工具
//! 都会被记录。`PostToolUse` 路径没有确认信息，仍按 `Edit` 与 `Write` 的参数推断。
//!
//! 两条路都把「编辑前内容」写成备份、把逐行 diff 写成一行 SQLite 记录，
//! 并按 `(session_id, tool_use_id)` 去重（同一次工具调用只落一行），再经 session-history 的
//! `record_effect` 注册「回滚文件」可逆变更。
//!
//! 编辑前内容优先取工具结构化结果里的镜像（`structured.diff.before` 与 `structured.created`，
//! 真实运行时才有），镜像不可用才退化为 `Edit` 反向替换 / `Write` 读历史备份。`created` 为真的
//! 记录表示这次编辑创建了文件：回退时删除该文件，而不是写回一个空文件。
//!
//! 回退由 session-history 编排：`BackupService::rollback` 对 created 记录删除文件、其余读取备份
//! 全量写回（不做原文件 hash 校验、没有 `OriginFileChanged` 失败分支），成功后把记录标记为已回退
//! 并删掉备份文件（记录行保留，它是「不被重复回退」的判据）；已回退的记录再次进入回退时按
//! `skipped` 幂等返回。
//!
//! 状态归属：文件历史只存 SQLite（每文件每次编辑一行 + 每会话每文件一条读取记录），进程内不留
//! 内存副本；备份文件落在备份根目录下的 `<session_id>/` 子目录，跨进程可读。

use context_management_contracts::session::MessageExt;
use std::path::PathBuf;
use std::sync::Arc;

use context_management_contracts::session::file_backup::{
    DiffHunk, DiffStats, FILE_BACKUP_SERVICE_KEY, FileBackupApi, FileEffectPayload,
    FileHistoryError, SessionFile, TurnDiff, TurnDiffFile, TurnDiffSummary,
};
use context_management_contracts::session::service::{SessionHistoryService, SessionService};
use context_management_contracts::session::session_history::{
    BackupService, CheckpointCtx, EffectRollbackReport, HistoryError, ReversibleEffect,
};
use context_management_contracts::session::{
    Message, MessageBlock, MessageId, MessageView, SessionError,
};
use core_contracts::SessionId;
use hook_management_contracts::ExecuteCodeAgentHookRequest;
use tool_execution_contracts::{ToolExecutionState, ToolInvocationResult, ToolOutcome};

use crate::codeagent::file_backup::backup_files::{
    Changes, Hunk, backup_file_name, backup_root, changes_for, content_hash, diff_stats,
    io_message, now_epoch_ms, now_iso8601, parse_changes, session_backup_dir,
};
use crate::codeagent::file_backup::events::FileBackupEvents;
use crate::codeagent::file_backup::store::{
    FileHistoryStore, MISSING_MESSAGE_INDEX, NewChange, StoredChange,
};

/// 日志 target。
pub(crate) const LOG_TARGET: &str = "codeagent_file_backup";
/// 订阅的 hook 事件名（`hook_management_contracts::services::PostToolUseHook`）。
const POST_TOOL_USE_EVENT: &str = "PostToolUse";
/// 注册到可逆变更注册表的说明文案。
const EFFECT_DESCRIPTION: &str = "回滚文件";
/// 文件历史数据库路径的环境变量覆写。
pub const FILE_HISTORY_DB_ENV: &str = "CODEAGENT3_FILE_HISTORY_DB";
/// 数据库文件缺省名（挂在系统临时目录下）。
const DEFAULT_DB_FILE: &str = "codeagent-file-history.db";
/// 总开关：禁用文件检查点（判定链最高优先级）。
const DISABLE_ENV: &str = "CODEAGENT3_DISABLE_FILE_CHECKPOINTING";
/// SDK 路径强制启用文件检查点。
const ENABLE_ENV: &str = "CODEAGENT3_ENABLE_SDK_FILE_CHECKPOINTING";
/// ACP 权限模式环境变量。
const ACP_PERMISSION_MODE_ENV: &str = "ACP_PERMISSION_MODE";
/// bypass 权限模式：工具实际写文件，必须有文件快照才能回退。
const BYPASS_PERMISSION_MODE: &str = "bypassPermissions";
/// `Edit` 工具名（大小写严格按工具名）。
const EDIT_TOOL: &str = "Edit";
/// `Write` 工具名（大小写严格按工具名）。
const WRITE_TOOL: &str = "Write";
/// 轮次摘要里用户提示的截断长度（字符数）。
const PREVIEW_CHARS: usize = 30;

/// `file-backup` 的插件配置。
#[derive(Clone, Debug, Default)]
pub struct FileBackupConfig {
    /// 文件历史数据库文件；`None` 时按环境变量或系统临时目录解析。
    pub db_path: Option<PathBuf>,
    /// 备份根目录；`None` 时按 `CODEAGENT3_FILE_HISTORY_DIR` 或系统临时目录解析。
    ///
    /// 备份文件存的是**编辑前文件内容**，正式运行时应与数据库一起落在数据目录下，而不是系统临时
    /// 目录（临时目录会被系统清理，多个 profile 也会互相看到同一会话目录）。
    pub backup_root: Option<PathBuf>,
}

impl FileBackupConfig {
    /// 解析数据库路径：显式 `db_path` 优先，其次 `CODEAGENT3_FILE_HISTORY_DB`，否则系统临时目录
    /// 下的固定文件名。
    pub fn resolve_db_path(&self) -> PathBuf {
        if let Some(path) = &self.db_path {
            return path.clone();
        }
        match crate::env_access::ENVIRONMENT.var(FILE_HISTORY_DB_ENV) {
            Ok(path) if !path.trim().is_empty() => PathBuf::from(path),
            _ => std::env::temp_dir().join(DEFAULT_DB_FILE),
        }
    }
}

/// `file_history_enabled` 判定链（每次调用实时判定，即时生效）。
///
/// ① `CODEAGENT3_DISABLE_FILE_CHECKPOINTING` 真值 → `false`（最高优先级，禁用）；
/// ② `CODEAGENT3_ENABLE_SDK_FILE_CHECKPOINTING` 真值 → `true`（SDK 路径强制启用）；
/// ③ `ACP_PERMISSION_MODE=bypassPermissions` → `true`（工具实际写文件，必须保留快照才能回退）；
/// ④ 缺省 `true`。
///
/// TODO(file-backup): 判定链末端应接 GlobalConfig 的 `fileCheckpointingEnabled`（默认 true，
/// 显式 false 才关闭）；配置模块尚未接入，当前缺省固定 `true`。
pub fn file_history_enabled() -> bool {
    if env_truthy(DISABLE_ENV) {
        return false;
    }
    if env_truthy(ENABLE_ENV) {
        return true;
    }
    if matches!(
        crate::env_access::ENVIRONMENT.var(ACP_PERMISSION_MODE_ENV),
        Ok(mode) if mode.trim() == BYPASS_PERMISSION_MODE
    ) {
        return true;
    }
    true
}

/// 环境变量按真值解析：`1` / `true` / `yes` / `on`（忽略大小写与首尾空白）。
fn env_truthy(name: &str) -> bool {
    match crate::env_access::ENVIRONMENT.var(name) {
        Ok(value) => matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        ),
        Err(_) => false,
    }
}

/// 一次「工具已完成」的归一化输入。
///
/// 两条事件来源都映射到这里：hook-management 的 `PostToolUse`（`ExecuteCodeAgentHookRequest.input`）
/// 与工具运行时的 `tool.execute.result`（`ToolResultNotice.result`）。字段与 `PostToolUse` 的
/// `tool_name` / `tool_use_id` / `tool_input` 一一对应。
#[derive(Clone, Debug)]
pub struct ToolCompletion {
    /// 工具执行所属会话。
    pub session_id: String,
    /// 工具名（`Edit` / `Write`）。
    pub tool_name: String,
    /// 工具调用 ID，用于两条事件来源去重。
    pub tool_use_id: String,
    /// 工具参数（`file_path`、`old_string`、`new_string` 或 `content`）。
    pub tool_input: serde_json::Value,
    /// 工具的结构化结果（`tool.execute.result` 来源才有）。
    ///
    /// `Write` / `Edit` 的定义在 `structured` 里回传 `{created, truncated, diff:{before, after,
    /// create}}`：`created` 精确表示「本次编辑创建了文件」，`diff.before` 是编辑前内容镜像（受
    /// 预览上限截断）。这是唯一能拿到编辑前内容的来源，`PostToolUse` 来源没有它。
    pub structured: Option<serde_json::Value>,
    /// 工具运行时确认的文件变更，每项对应这次调用提交的一个文件。
    ///
    /// `Some` 表示该来源给出了确认结果：空列表即这次调用没有改文件。`None` 表示来源没有
    /// 确认信息，只能按 `Edit` / `Write` 的参数推断。运行时只给成功的调用附加上报内容。
    pub file_edits: Option<Vec<tool_execution_contracts::ToolFileEdit>>,
}

impl ToolCompletion {
    /// 从 `PostToolUse` 的 hook 请求读取：`input` 由 hook-management 的 `hook_request` 构造。
    pub fn from_hook_request(request: &ExecuteCodeAgentHookRequest) -> Self {
        let input = &request.input;
        Self {
            session_id: request.session_id.clone(),
            tool_name: input
                .get("tool_name")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_string(),
            tool_use_id: input
                .get("tool_use_id")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_string(),
            tool_input: input
                .get("tool_input")
                .cloned()
                .unwrap_or(serde_json::Value::Null),
            structured: None,
            file_edits: None,
        }
    }

    /// 从 `tool.execute.result` 的工具调用结果读取。
    ///
    /// 只取「真正执行过且成功完成」的调用：未执行（`NotStarted`）、执行异常、业务错误
    /// （`ToolResult::is_error`）与拒绝都不建立文件变更——与 hook-management 把成功完成映射为
    /// `PostToolUse`、其余映射为失败/拒绝事件的口径一致。参数取改写后的生效参数，缺失时回退原始
    /// 调用参数。
    pub fn from_tool_result(result: &ToolInvocationResult) -> Option<Self> {
        if result.execution() == ToolExecutionState::NotStarted {
            return None;
        }
        match result.outcome() {
            Ok(ToolOutcome::Completed(output)) if !output.is_error => {}
            _ => return None,
        }
        let call = result.call();
        if call.name.as_str().is_empty() {
            return None;
        }
        Some(Self {
            session_id: result.caller().session_id().as_str().to_string(),
            tool_name: call.name.as_str().to_string(),
            tool_use_id: call.call_id.as_str().to_string(),
            tool_input: result
                .effective_arguments()
                .cloned()
                .unwrap_or_else(|| call.arguments.clone()),
            structured: match result.outcome() {
                Ok(ToolOutcome::Completed(output)) => output.structured.clone(),
                _ => None,
            },
            file_edits: Some(result.file_edits().to_vec()),
        })
    }
}

/// 工具结果里能直接用的「编辑前镜像」。
#[derive(Clone, Debug)]
struct PreImage {
    /// 编辑前文件内容；`created` 为真时是空串。
    content: String,
    /// 本次编辑是否创建了文件（编辑前文件不存在）。
    created: bool,
}

/// 从结构化结果解析编辑前镜像。
///
/// 只信任完全精确的值：结果带 `error`、或 `truncated` 为真（`before` 被预览上限截断）时返回
/// `None`，让调用方回落到参数反推 / 历史备份。`created` 不受截断影响（它是布尔事实）。
fn observed_pre_image(structured: Option<&serde_json::Value>) -> Option<PreImage> {
    let value = structured?;
    if value.get("error").is_some_and(|error| !error.is_null()) {
        return None;
    }
    let diff = value.get("diff")?;
    let truncated = value
        .get("truncated")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let created = value
        .get("created")
        .and_then(serde_json::Value::as_bool)
        .or_else(|| diff.get("create").and_then(serde_json::Value::as_bool))
        .unwrap_or(false);
    if created {
        return Some(PreImage {
            content: String::new(),
            created: true,
        });
    }
    if truncated {
        return None;
    }
    let before = diff.get("before").and_then(serde_json::Value::as_str)?;
    Some(PreImage {
        content: before.to_string(),
        created: false,
    })
}

/// 一次工具编辑解析出来的参数：一次调用改了几个文件，就有几个 `ToolEdit`。
#[derive(Clone, Debug)]
struct ToolEdit {
    /// 工具名。
    tool_name: String,
    /// 这次工具调用的 ID：去重键，也用来在会话视图里定位所在消息。
    tool_use_id: String,
    /// 被编辑文件的目标路径。
    file_path: PathBuf,
    /// 工具参数里能还原编辑前内容的部分。
    kind: EditKind,
}

/// 工具参数里用于还原「编辑前内容」的信息。
#[derive(Clone, Debug)]
enum EditKind {
    /// `Edit`：把当前内容里的 `new_string` 反向替换成 `old_string`。
    Edit {
        old_string: String,
        new_string: String,
        replace_all: bool,
    },
    /// `Write` 等整文件写入：参数里没有可用于还原的内容，旧内容取该文件最近一次备份。
    Write,
}

impl ToolEdit {
    /// 解析这次调用改了哪些文件。没有任何文件变更时返回空列表。
    ///
    /// 来源给出了确认结果时以它为准，不依赖工具名和参数字段名，所以任何上报变更的工具
    /// 都会被记录，未上报的调用不记。来源没有确认信息（`PostToolUse`）时，按 `Edit` /
    /// `Write` 的参数推断。
    fn parse(completion: &ToolCompletion) -> Vec<Self> {
        if let Some(edits) = &completion.file_edits {
            return edits
                .iter()
                .filter_map(|edit| {
                    let path = edit.path();
                    (!path.is_empty()).then(|| Self {
                        tool_name: completion.tool_name.clone(),
                        tool_use_id: completion.tool_use_id.clone(),
                        file_path: PathBuf::from(path),
                        kind: Self::kind(completion),
                    })
                })
                .collect();
        }
        let kind = match completion.tool_name.as_str() {
            EDIT_TOOL => EditKind::Edit {
                old_string: text_field(&completion.tool_input, "old_string"),
                new_string: text_field(&completion.tool_input, "new_string"),
                replace_all: completion
                    .tool_input
                    .get("replace_all")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false),
            },
            WRITE_TOOL => EditKind::Write,
            _ => return Vec::new(),
        };
        let file_path = completion
            .tool_input
            .get("file_path")
            .or_else(|| completion.tool_input.get("path"))
            .and_then(serde_json::Value::as_str);
        let Some(file_path) = file_path.filter(|path| !path.is_empty()) else {
            return Vec::new();
        };
        vec![Self {
            tool_name: completion.tool_name.clone(),
            tool_use_id: completion.tool_use_id.clone(),
            file_path: PathBuf::from(file_path),
            kind,
        }]
    }

    /// 结构化结果可用时不需要还原；否则 `Edit` 可由参数反向替换，其余取历史备份。
    fn kind(completion: &ToolCompletion) -> EditKind {
        if completion.tool_name == EDIT_TOOL {
            EditKind::Edit {
                old_string: text_field(&completion.tool_input, "old_string"),
                new_string: text_field(&completion.tool_input, "new_string"),
                replace_all: completion
                    .tool_input
                    .get("replace_all")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false),
            }
        } else {
            EditKind::Write
        }
    }
}

/// 取工具参数里的字符串字段，缺失或非字符串按空串处理。
fn text_field(input: &serde_json::Value, name: &str) -> String {
    input
        .get(name)
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// file-backup 业务实现：实现 [`FileBackupApi`]（文件视图与轮次 diff 查询）、`BackupService`
/// （回退 / 检查点 / 恢复钩子），并对外提供 [`FileBackup::on_post_tool_use`]。
#[derive(Clone)]
pub struct FileBackup {
    /// 文件历史 SQLite 存储（每文件每次编辑一行 + 每会话读取记录）。
    store: FileHistoryStore,
    /// 会话服务：读消息视图，用于定位编辑所在消息与按 user 消息分轮。
    session: Arc<SessionService>,
    /// session-history 服务：注册可逆变更。
    session_history: Arc<SessionHistoryService>,
    /// `file-history/updated` 发布端口。
    events: Arc<dyn FileBackupEvents>,
    /// 备份根目录覆写（缺省按环境变量或系统临时目录解析）。
    backup_root_override: Option<PathBuf>,
}

impl FileBackup {
    /// 组装业务实例。
    pub fn new(
        store: FileHistoryStore,
        session: Arc<SessionService>,
        session_history: Arc<SessionHistoryService>,
        events: Arc<dyn FileBackupEvents>,
    ) -> Self {
        Self {
            store,
            session,
            session_history,
            events,
            backup_root_override: None,
        }
    }

    /// 覆写备份根目录（缺省按 `CODEAGENT3_FILE_HISTORY_DIR` 或系统临时目录解析）。
    #[must_use]
    pub fn with_backup_root(mut self, root: PathBuf) -> Self {
        self.backup_root_override = Some(root);
        self
    }

    /// 处理 `PostToolUse`：识别 `Edit` / `Write`，为编辑前内容建立 `{hash}@v{n}` 备份、写入一行
    /// 文件变更记录，并注册「回滚文件」可逆变更。
    ///
    /// 只处理本事件：`hook_name` 非空且不是 `PostToolUse` 时直接返回（事件类型本身已限定该事件，
    /// 空名字按本事件处理）。总开关关闭、工具不是 `Edit`/`Write`、文件已不存在时同样空操作。
    pub async fn on_post_tool_use(
        &self,
        request: ExecuteCodeAgentHookRequest,
    ) -> Result<(), FileHistoryError> {
        if !request.hook_name.is_empty() && request.hook_name != POST_TOOL_USE_EVENT {
            return Ok(());
        }
        let completion = ToolCompletion::from_hook_request(&request);
        self.record_completion(completion).await
    }

    /// 处理 `tool.execute.result`（工具运行时的结果事件）：真实运行时里工具结果的来源。
    ///
    /// 与 [`FileBackup::on_post_tool_use`] 汇入同一条落库路径，按 `(session_id, tool_use_id)`
    /// 去重，同一次工具调用只写一行。
    pub async fn on_tool_result(
        &self,
        result: &ToolInvocationResult,
    ) -> Result<(), FileHistoryError> {
        let Some(completion) = ToolCompletion::from_tool_result(result) else {
            return Ok(());
        };
        self.record_completion(completion).await
    }

    /// 两条事件来源共用的落库路径：还原编辑前内容、写备份、写一行记录、登记可逆变更。
    async fn record_completion(&self, completion: ToolCompletion) -> Result<(), FileHistoryError> {
        if !file_history_enabled() {
            return Ok(());
        }
        let edits = ToolEdit::parse(&completion);
        let Some(edit) = edits.first().cloned() else {
            return Ok(());
        };
        // 存储按 `(session_id, tool_use_id)` 唯一，一次调用只落一行；现有工具每次调用
        // 只改一个文件。出现多文件调用时这里只记第一个，存储约束需要另行扩展。
        if edits.len() > 1 {
            tracing::debug!(
                target: LOG_TARGET,
                tool = edit.tool_name,
                skipped_files = edits.len() - 1,
                "file_backup_additional_files_skipped"
            );
        }
        if completion.session_id.is_empty() {
            tracing::warn!(
                target: LOG_TARGET,
                tool = edit.tool_name,
                "file_backup_post_tool_use_skipped_empty_session"
            );
            return Ok(());
        }
        // 去重依赖工具调用 ID：两条来源可能先后到达同一次调用，没有 ID 就无法判重。
        if edit.tool_use_id.is_empty() {
            tracing::debug!(
                target: LOG_TARGET,
                tool = edit.tool_name,
                "file_backup_skipped_missing_tool_use_id"
            );
            return Ok(());
        }
        let session_id = SessionId::from(completion.session_id.clone());
        if self
            .store
            .tool_use_recorded(session_id.as_str(), &edit.tool_use_id)
            .map_err(store_file_error)?
        {
            tracing::debug!(
                target: LOG_TARGET,
                tool = edit.tool_name,
                "file_backup_duplicate_tool_use_skipped"
            );
            return Ok(());
        }
        // 工具已完成：当前内容＝编辑后内容。
        let current = match std::fs::read(&edit.file_path) {
            Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                tracing::debug!(
                    target: LOG_TARGET,
                    tool = edit.tool_name,
                    "file_backup_post_tool_use_file_missing"
                );
                return Ok(());
            }
            Err(error) => {
                tracing::warn!(
                    target: LOG_TARGET,
                    tool = edit.tool_name,
                    error = %io_message("read edited file", &error),
                    "file_backup_post_tool_use_read_failed"
                );
                return Ok(());
            }
        };
        let pre_image =
            self.pre_image(&session_id, &edit, &current, completion.structured.as_ref())?;
        let changes = changes_for(&pre_image.content, &current);
        let version = self
            .store
            .latest_version(session_id.as_str(), &edit.file_path)
            .map_err(store_file_error)?
            .unwrap_or(0)
            .saturating_add(1);
        let backup_file_name =
            backup_file_name(&content_hash(pre_image.content.as_bytes()), version);
        self.write_backup(&session_id, &backup_file_name, pre_image.content.as_bytes())?;
        let (message_id, uuid, message_index) = self.locate_message(&session_id, &edit.tool_use_id);
        let created_at = now_iso8601();
        let changes_json = serde_json::to_string(&changes).map_err(|error| {
            FileHistoryError::Io(format!("serialize file changes failed: {error}"))
        })?;
        let record_id = match self
            .store
            .insert_change(&NewChange {
                session_id: session_id.as_str(),
                message_id: &message_id.0,
                uuid: &uuid,
                message_index,
                file_path: &edit.file_path,
                backup_file_name: &backup_file_name,
                version,
                changes: &changes_json,
                created_at: &created_at,
                tool_use_id: &edit.tool_use_id,
                created: pre_image.created,
            })
            .map_err(store_file_error)?
        {
            Some(record_id) => record_id,
            None => {
                // 另一条来源在判重与写入之间抢先落库：同一工具调用只保留一行。
                tracing::debug!(
                    target: LOG_TARGET,
                    tool = edit.tool_name,
                    "file_backup_duplicate_tool_use_skipped"
                );
                return Ok(());
            }
        };
        self.store
            .touch_read(session_id.as_str(), &edit.file_path, now_epoch_ms())
            .map_err(store_file_error)?;
        self.events.history_updated(&session_id);
        self.record_effect(
            &session_id,
            &message_id,
            FileEffectPayload {
                file_path: edit.file_path.clone(),
                backup_file_name,
                record_id: Some(record_id),
                created: pre_image.created,
            },
            &created_at,
        )
        .await;
        Ok(())
    }

    /// 把「回滚文件」登记到 session-history；失败只 warn（fail-soft，不阻塞编辑主流程）。
    async fn record_effect(
        &self,
        session_id: &SessionId,
        message_id: &MessageId,
        payload: FileEffectPayload,
        recorded_at: &str,
    ) {
        let payload = match serde_json::to_value(payload) {
            Ok(payload) => payload,
            Err(error) => {
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = session_id.as_str(),
                    error = %error,
                    "file_backup_effect_payload_failed"
                );
                return;
            }
        };
        let effect = ReversibleEffect {
            message_id: message_id.clone(),
            service_key: FILE_BACKUP_SERVICE_KEY.to_string(),
            payload,
            recorded_at: recorded_at.to_string(),
            description: EFFECT_DESCRIPTION.to_string(),
        };
        if let Err(error) = self
            .session_history
            .api
            .record_effect(session_id, message_id.clone(), effect)
            .await
        {
            tracing::warn!(
                target: LOG_TARGET,
                session_id = session_id.as_str(),
                error = ?error,
                "file_backup_record_effect_failed"
            );
        }
    }

    /// 还原编辑前内容，并判定这次编辑是否**创建**了文件。
    ///
    /// 优先用工具结构化结果里的镜像（`Write` / `Edit` 的 `structured.diff.before` 与 `created`），
    /// 它是唯一可信的编辑前状态；镜像缺失（`PostToolUse` 来源、结果被预算截断、旧版工具）时退化为：
    ///
    /// - `Edit`：把当前内容里的 `new_string` 反向替换成 `old_string`（`replace_all` 时全部替换，
    ///   否则只替换第一处）；
    /// - `Write`：参数里只有新内容，旧内容取该文件最近一次未回退记录的备份。
    fn pre_image(
        &self,
        session_id: &SessionId,
        edit: &ToolEdit,
        current: &str,
        structured: Option<&serde_json::Value>,
    ) -> Result<PreImage, FileHistoryError> {
        if let Some(pre_image) = observed_pre_image(structured) {
            return Ok(pre_image);
        }
        let content = match &edit.kind {
            EditKind::Edit {
                old_string,
                new_string,
                replace_all,
            } => {
                let previous = if *replace_all {
                    current.replace(new_string.as_str(), old_string.as_str())
                } else {
                    current.replacen(new_string.as_str(), old_string.as_str(), 1)
                };
                if previous == current && new_string != old_string {
                    // 反向替换没命中：文件内容可能在写入后又被改动（或工具改写了空白）。
                    tracing::debug!(
                        target: LOG_TARGET,
                        replace_all = *replace_all,
                        "file_backup_reverse_replace_missed"
                    );
                }
                previous
            }
            EditKind::Write => {
                match self
                    .store
                    .latest_backup_file(session_id.as_str(), &edit.file_path)
                    .map_err(store_file_error)?
                {
                    Some(backup_name) => {
                        match std::fs::read(self.backup_dir(session_id).join(&backup_name)) {
                            Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
                            Err(error) => {
                                tracing::warn!(
                                    target: LOG_TARGET,
                                    error = %io_message("read previous backup", &error),
                                    "file_backup_write_previous_backup_unreadable"
                                );
                                current.to_string()
                            }
                        }
                    }
                    None => {
                        // 没有镜像也没有历史备份：只能以当前内容为旧内容（changes 为空），此时既
                        // 不知道是否新建文件，也给不出 diff。真实运行时的 Write 会带结构化镜像，
                        // 走到这里只剩 PostToolUse 来源或镜像被截断的旧调用。
                        tracing::debug!(
                            target: LOG_TARGET,
                            "file_backup_write_without_prior_backup"
                        );
                        current.to_string()
                    }
                }
            }
        };
        Ok(PreImage {
            content,
            created: false,
        })
    }

    /// 在会话消息视图里定位 `tool_use_id` 所在消息，返回 `(message_id, uuid, message_index)`。
    ///
    /// 找不到时退化为最后一条 assistant 消息并 warn；会话或消息都取不到时用空 ID 与
    /// [`MISSING_MESSAGE_INDEX`]——记录仍照常写入，不因定位失败丢数据。
    fn locate_message(
        &self,
        session_id: &SessionId,
        tool_use_id: &str,
    ) -> (MessageId, String, i64) {
        let Ok(view) = self.session.api.get_session_messages(session_id, None) else {
            tracing::warn!(
                target: LOG_TARGET,
                session_id = session_id.as_str(),
                "file_backup_message_lookup_failed"
            );
            return (
                MessageId(String::new()),
                String::new(),
                MISSING_MESSAGE_INDEX,
            );
        };
        let matched = if tool_use_id.is_empty() {
            None
        } else {
            view.messages
                .iter()
                .position(|message| contains_tool_use(message, tool_use_id))
        };
        let index = matched.or_else(|| {
            tracing::warn!(
                target: LOG_TARGET,
                session_id = session_id.as_str(),
                "file_backup_message_anchor_missing"
            );
            view.messages
                .iter()
                .rposition(|message| matches!(message, Message::Assistant(_)))
        });
        let Some(index) = index else {
            return (
                MessageId(String::new()),
                String::new(),
                MISSING_MESSAGE_INDEX,
            );
        };
        let message = &view.messages[index];
        (
            message.head().id.clone(),
            message.head().uuid.clone(),
            index as i64,
        )
    }

    /// 会话备份目录：`<root>/<session_id>`。
    fn backup_dir(&self, session_id: &SessionId) -> PathBuf {
        let root = self
            .backup_root_override
            .clone()
            .unwrap_or_else(backup_root);
        session_backup_dir(&root, session_id)
    }

    /// 写入备份文件（内容＝编辑前内容）：目录不存在先创建，同名备份已存在则不覆盖。
    fn write_backup(
        &self,
        session_id: &SessionId,
        name: &str,
        content: &[u8],
    ) -> Result<(), FileHistoryError> {
        let directory = self.backup_dir(session_id);
        std::fs::create_dir_all(&directory)
            .map_err(|error| FileHistoryError::Io(io_message("create backup directory", &error)))?;
        let path = directory.join(name);
        if path.exists() {
            return Ok(());
        }
        std::fs::write(&path, content)
            .map_err(|error| FileHistoryError::Io(io_message("write backup file", &error)))
    }

    /// 只读预览从指定消息（含）至今的文件净变化。与 effects_in_range 使用同一消息边界，
    /// 不触发回退、不更新历史记录，也不把一份文件的多次编辑累加成多份变化。
    pub(crate) fn message_diff(
        &self,
        session_id: &SessionId,
        message_id: &str,
        include_patch: bool,
        expected_cwd: &std::path::Path,
    ) -> Result<Vec<super::MessageDiffFile>, FileHistoryError> {
        let cwd = self
            .session
            .api
            .get_cwd(session_id)
            .map_err(session_read_error)?;
        if cwd != expected_cwd {
            return Err(FileHistoryError::OriginFileChanged);
        }
        if !file_history_enabled() {
            return Ok(Vec::new());
        }
        let view = self
            .session
            .api
            .get_session_messages(session_id, None)
            .map_err(session_read_error)?;
        let Some(from) = message_index(&view, &MessageId(message_id.into())) else {
            return Ok(Vec::new());
        };
        let inputs = self
            .store
            .diff_inputs(session_id.as_str(), from, &view.messages)
            .map_err(store_file_error)?;
        let files = super::message_diff::compare(
            &cwd,
            &self.backup_dir(session_id),
            inputs,
            include_patch,
        )?;
        if self
            .session
            .api
            .get_cwd(session_id)
            .map_err(session_read_error)?
            != cwd
        {
            return Err(FileHistoryError::OriginFileChanged);
        }
        Ok(files)
    }

    /// 确认会话在会话服务里可见；不可见按 `SessionNotFound` 上报（契约的软失败口径）。
    fn ensure_session(&self, session_id: &SessionId) -> Result<(), FileHistoryError> {
        self.session
            .api
            .get_cwd(session_id)
            .map(|_| ())
            .map_err(session_read_error)
    }
}

fn session_read_error(error: SessionError) -> FileHistoryError {
    match error {
        SessionError::NotFound => FileHistoryError::SessionNotFound,
        _ => FileHistoryError::Io("session read failed".to_string()),
    }
}

/// 消息里是否含有指定 ID 的工具调用块。
fn contains_tool_use(message: &Message, tool_use_id: &str) -> bool {
    message.blocks().iter().any(
        |block| matches!(block, MessageBlock::ToolUse { id, .. } if id.as_str() == tool_use_id),
    )
}

/// 消息在会话视图里的下标；不存在时返回 `None`。
fn message_index(view: &MessageView, message_id: &MessageId) -> Option<i64> {
    view.messages
        .iter()
        .position(|message| &message.head().id == message_id)
        .and_then(|index| i64::try_from(index).ok())
}

/// 消息里第一段文本（轮次摘要的提示预览来源）。
fn message_text(message: &Message) -> String {
    message
        .blocks()
        .iter()
        .find_map(|block| match block {
            MessageBlock::Text { text } if !text.trim().is_empty() => Some(text.as_str()),
            _ => None,
        })
        .unwrap_or_default()
        .to_string()
}

/// 是否是一条**真实用户提示**：轮次边界只认它。
///
/// 会话视图里的用户消息并不都是用户提交：附件（`date_change`、`token_usage`）是
/// `Message::Attachment`；压缩摘要是合成消息
/// （`synthesized` + `meta.isCompactSummary`）；hook 的 system-reminder 以普通 user 文本注入。
/// 把它们当轮次起点会把同一轮切碎——文件变更于是被挂到一条空消息上，`messageID` 与
/// `userPromptPreview` 都指错。工具结果消息是 `Message::Tool`，本来就不在候选里。
fn is_user_prompt(message: &Message) -> bool {
    match message {
        Message::User(body) => {
            !body.synthesized && !is_compact_summary(message) && !is_system_reminder(message)
        }
        _ => false,
    }
}

/// 压缩摘要消息（`meta.isCompactSummary = true`）：不是用户提交的提示。
fn is_compact_summary(message: &Message) -> bool {
    message
        .head()
        .meta
        .get("isCompactSummary")
        .and_then(serde_json::Value::as_bool)
        == Some(true)
}

/// hook 注入的 system-reminder 用户消息：以 `<system-reminder>` 开头的纯注入文本。
///
/// TODO(file-backup): 这类消息应在产生侧标成 `MessageKind::HookResult`，届时这里可删除。
fn is_system_reminder(message: &Message) -> bool {
    message_text(message)
        .trim_start()
        .starts_with("<system-reminder>")
}

/// 文本前 `PREVIEW_CHARS` 个字符（按字符而不是字节截断）。
fn preview(text: &str) -> String {
    text.chars().take(PREVIEW_CHARS).collect()
}

/// SQLite 错误 → 业务错误：只保留存储层说明，不带路径。
fn store_file_error(error: String) -> FileHistoryError {
    FileHistoryError::Io(format!("file history storage failed: {error}"))
}

/// SQLite 错误 → 回退服务错误（`HistoryError::Io`，同样不带路径）。
fn store_history_error(error: String) -> HistoryError {
    HistoryError::Io(format!("file history storage failed: {error}"))
}

/// 服务内部错误：`HistoryError::Service("file", ...)`。
fn service_error(message: impl Into<String>) -> HistoryError {
    HistoryError::Service(FILE_BACKUP_SERVICE_KEY.to_string(), message.into())
}

/// 一条变更记录 → 可逆变更（回退载荷含 `record_id`）。
fn to_reversible_effect(change: &StoredChange) -> ReversibleEffect {
    let payload = serde_json::to_value(FileEffectPayload {
        file_path: change.file_path.clone(),
        backup_file_name: change.backup_file_name.clone(),
        record_id: Some(change.id),
        created: change.created,
    })
    .unwrap_or(serde_json::Value::Null);
    ReversibleEffect {
        message_id: MessageId(change.message_id.clone()),
        service_key: FILE_BACKUP_SERVICE_KEY.to_string(),
        payload,
        recorded_at: change.created_at.clone(),
        description: EFFECT_DESCRIPTION.to_string(),
    }
}

/// 轮次内按文件聚合的 diff。
struct FileAggregate {
    file_path: PathBuf,
    insertions: u32,
    deletions: u32,
    hunks: Vec<DiffHunk>,
    /// 该文件在本轮的第一条记录是否创建了文件（工具结果给出的精确事实）。
    created: bool,
}

impl FileAggregate {
    /// 是否新文件：本轮的第一条记录创建了它，且本轮没有删除行。
    fn is_new_file(&self) -> bool {
        self.created && self.deletions == 0
    }
}

impl FileBackupApi for FileBackup {
    /// 会话文件列表：以 SQLite 的读取记录为数据源，按最近读取时间降序、路径升序；大小取当前
    /// 文件 metadata（文件已不存在记 0）。总开关关闭时空返回。
    fn get_session_files(
        &self,
        session_id: &SessionId,
    ) -> Result<Vec<SessionFile>, FileHistoryError> {
        if !file_history_enabled() {
            return Ok(Vec::new());
        }
        self.ensure_session(session_id)?;
        let entries = self
            .store
            .files_for_session(session_id.as_str())
            .map_err(store_file_error)?;
        let mut files: Vec<SessionFile> = entries
            .into_iter()
            .map(|entry| SessionFile {
                size: std::fs::metadata(&entry.file_path)
                    .map(|metadata| metadata.len())
                    .unwrap_or(0),
                file_path: entry.file_path,
                last_read_at: entry.last_read_at,
            })
            .collect();
        files.sort_by(|left, right| {
            right
                .last_read_at
                .cmp(&left.last_read_at)
                .then_with(|| left.file_path.cmp(&right.file_path))
        });
        Ok(files)
    }

    /// 轮次 diff：按**真实用户提示**分轮（见 `is_user_prompt`），把落在该轮消息区间内的未回退
    /// 变更按文件聚合，hunk 从 `changes` 列反序列化；没有任何文件变更的轮次不输出。会话不存在返回
    /// `SessionNotFound`。
    fn get_turn_diffs(&self, session_id: &SessionId) -> Result<Vec<TurnDiff>, FileHistoryError> {
        if !file_history_enabled() {
            return Ok(Vec::new());
        }
        let Ok(view) = self.session.api.get_session_messages(session_id, None) else {
            return Err(FileHistoryError::SessionNotFound);
        };
        let changes = self
            .store
            .changes_for_session(session_id.as_str())
            .map_err(store_file_error)?;
        // 每条真实用户提示开启一轮，区间为 [该提示下标, 下一条提示下标)。附件、工具结果、压缩
        // 摘要与 system-reminder 都在轮内，不作为边界。
        let mut starts: Vec<usize> = view
            .messages
            .iter()
            .enumerate()
            .filter(|(_, message)| is_user_prompt(message))
            .map(|(index, _)| index)
            .collect();
        starts.sort_unstable();
        let mut turns = Vec::with_capacity(starts.len());
        for (turn_index, &start) in starts.iter().enumerate() {
            let end = starts
                .get(turn_index + 1)
                .copied()
                .unwrap_or(view.messages.len());
            let user = &view.messages[start];
            let mut files: Vec<FileAggregate> = Vec::new();
            for change in changes.iter().filter(|change| {
                change.message_index >= start as i64 && change.message_index < end as i64
            }) {
                let parsed = parse_changes(&change.changes);
                match files
                    .iter_mut()
                    .find(|aggregate| aggregate.file_path == change.file_path)
                {
                    Some(aggregate) => {
                        aggregate.insertions =
                            aggregate.insertions.saturating_add(parsed.insertions);
                        aggregate.deletions = aggregate.deletions.saturating_add(parsed.deletions);
                        aggregate
                            .hunks
                            .extend(parsed.hunks.into_iter().map(to_diff_hunk));
                    }
                    None => files.push(FileAggregate {
                        file_path: change.file_path.clone(),
                        insertions: parsed.insertions,
                        deletions: parsed.deletions,
                        hunks: parsed.hunks.into_iter().map(to_diff_hunk).collect(),
                        created: change.created,
                    }),
                }
            }
            let timestamp = if user.head().timestamp.is_empty() {
                changes
                    .iter()
                    .find(|change| {
                        change.message_index >= start as i64 && change.message_index < end as i64
                    })
                    .map(|change| change.created_at.clone())
                    .unwrap_or_default()
            } else {
                user.head().timestamp.clone()
            };
            let mut stats = DiffStats::default();
            for aggregate in &files {
                stats.insertions = stats.insertions.saturating_add(aggregate.insertions);
                stats.deletions = stats.deletions.saturating_add(aggregate.deletions);
                stats.files_changed.push(aggregate.file_path.clone());
            }
            let files: Vec<TurnDiffFile> = files
                .into_iter()
                .map(|aggregate| {
                    let is_new_file = aggregate.is_new_file();
                    TurnDiffFile {
                        file_path: aggregate.file_path,
                        insertions: aggregate.insertions,
                        deletions: aggregate.deletions,
                        is_new_file,
                        hunks: aggregate.hunks,
                    }
                })
                .collect();
            // 没有任何文件变更的轮次不输出：调用方只关心「这一轮改了什么」。
            if files.is_empty() {
                continue;
            }
            turns.push(TurnDiff {
                summary: TurnDiffSummary {
                    turn_index,
                    message_id: user.head().id.clone(),
                    user_prompt_preview: preview(&message_text(user)),
                    timestamp,
                    stats,
                },
                files,
            });
        }
        Ok(turns)
    }
}

/// 契约里的 hunk（业务视图）。
fn to_diff_hunk(hunk: Hunk) -> DiffHunk {
    DiffHunk {
        old_start: hunk.old_start,
        old_line_count: hunk.old_lines,
        new_start: hunk.new_start,
        new_line_count: hunk.new_lines,
        lines: hunk.lines,
    }
}

impl BackupService for FileBackup {
    fn service_key(&self) -> &'static str {
        FILE_BACKUP_SERVICE_KEY
    }

    /// 从 SQLite 里查回退范围内的未回退变更：先把 from/to 消息映射成消息下标，再按区间取行。
    /// 会话或消息缺失时返回空列表（不报错，回退编排按「范围内无变更」处理）。
    fn effects_in_range(
        &self,
        session_id: &SessionId,
        from: &MessageId,
        to: Option<&MessageId>,
    ) -> Result<Vec<ReversibleEffect>, HistoryError> {
        let Ok(view) = self.session.api.get_session_messages(session_id, None) else {
            return Ok(Vec::new());
        };
        let Some(from_index) = message_index(&view, from) else {
            return Ok(Vec::new());
        };
        let to_index = match to {
            Some(message_id) => match message_index(&view, message_id) {
                Some(index) => index,
                None => return Ok(Vec::new()),
            },
            None => i64::try_from(view.messages.len()).unwrap_or(i64::MAX),
        };
        if from_index > to_index {
            return Ok(Vec::new());
        }
        let changes = self
            .store
            .range_changes(session_id.as_str(), from_index, to_index)
            .map_err(store_history_error)?;
        Ok(changes.iter().map(to_reversible_effect).collect())
    }

    /// 文件回退：把目标文件恢复到这次编辑之前的状态。
    ///
    /// - 记录标了 `created`（这次编辑**创建**了文件）：删除目标文件，文件本来就不在也算成功；
    /// - 否则：读备份文件并全量写回目标路径（父目录不存在先创建）。只要备份文件存在就成功——
    ///   不做原文件 hash 校验，也没有 `OriginFileChanged` 失败分支。
    ///
    /// 幂等：记录已经是 `reverted` 时直接返回 `skipped = 1`，不碰文件、不碰备份（防止同一变更被
    /// 回退两次而删掉用户后来重建的文件）。
    ///
    /// 成功回退后删除该记录的备份文件：备份内容是编辑前文件内容，回退后它的两个读者（本记录的
    /// 回退、`Write` 还原旧内容）都只看未回退记录，留着只是把文件内容副本长期堆在临时目录。
    /// **记录行保留**并置 `reverted = 1`——它就是「不被重复回退」的判据，同时保留该轮的 diff 历史。
    ///
    /// 备份文件缺失（且不是 created 记录）才返回 `Io`。
    fn rollback(
        &self,
        session_id: &SessionId,
        effect: &ReversibleEffect,
    ) -> Result<EffectRollbackReport, HistoryError> {
        let payload: FileEffectPayload = serde_json::from_value(effect.payload.clone())
            .map_err(|error| service_error(format!("invalid file effect payload: {error}")))?;
        let recorded = match payload.record_id {
            Some(record_id) => self.store.record(record_id).map_err(store_history_error)?,
            None => None,
        };
        // 幂等闸门：已回退过的记录不再执行任何文件操作。
        if recorded.as_ref().is_some_and(|change| change.reverted) {
            tracing::debug!(
                target: LOG_TARGET,
                session_id = session_id.as_str(),
                "file_backup_rollback_already_reverted"
            );
            return Ok(EffectRollbackReport {
                rolled_back: 0,
                skipped: 1,
                checkpoint_reason: None,
                checkpoint_step_id: None,
                diff_stats: None,
            });
        }
        let backup_path = self.backup_dir(session_id).join(&payload.backup_file_name);
        // created 记录的备份内容是空文件，回退不需要它：备份已缺失也照样能完成删除。
        let backup_content = if payload.created {
            Vec::new()
        } else {
            std::fs::read(&backup_path)
                .map_err(|error| HistoryError::Io(io_message("read backup file", &error)))?
        };
        // 回退前的当前内容只用于 diff 统计，不参与成功判定。
        let current = std::fs::read(&payload.file_path).ok();
        if payload.created {
            match std::fs::remove_file(&payload.file_path) {
                Ok(()) => {}
                // 文件已经被删掉：目标状态已达成，按成功处理。
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(HistoryError::Io(io_message("remove created file", &error)));
                }
            }
        } else {
            if let Some(parent) = payload.file_path.parent()
                && !parent.as_os_str().is_empty()
            {
                std::fs::create_dir_all(parent).map_err(|error| {
                    HistoryError::Io(io_message("create parent directory", &error))
                })?;
            }
            std::fs::write(&payload.file_path, &backup_content)
                .map_err(|error| HistoryError::Io(io_message("write original file", &error)))?;
        }
        if let Some(record_id) = payload.record_id
            && let Err(error) = self.store.mark_reverted(record_id)
        {
            tracing::warn!(
                target: LOG_TARGET,
                session_id = session_id.as_str(),
                error = %error,
                "file_backup_mark_reverted_failed"
            );
        }
        // 文件已恢复（或删除）：这是文件历史的真实变化，立即通知订阅方，不依赖后续轮次检查点。
        // 回退由 HTTP 或压缩准备触发，未必还有下一次 `TurnEnd`，靠检查点补发会让视图长时间陈旧。
        self.events.history_updated(session_id);
        // 目标状态已达成：记录行保留（置 reverted）作为重复回退的判据，备份文件在没有其它未回退
        // 记录引用时删除。备份名是 `{内容 hash}@v{版本}`，不同文件可能共用同一个备份文件。
        let still_referenced = self
            .store
            .backup_referenced_by_live_record(session_id.as_str(), &payload.backup_file_name)
            .unwrap_or(true);
        if !still_referenced
            && let Err(error) = std::fs::remove_file(&backup_path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(
                target: LOG_TARGET,
                session_id = session_id.as_str(),
                error = %io_message("remove backup file", &error),
                "file_backup_remove_backup_failed"
            );
        }
        if let Err(error) =
            self.store
                .touch_read(session_id.as_str(), &payload.file_path, now_epoch_ms())
        {
            tracing::warn!(
                target: LOG_TARGET,
                session_id = session_id.as_str(),
                error = %error,
                "file_backup_touch_read_failed"
            );
        }
        let current_text = current.as_deref().unwrap_or_default();
        let stats = if payload.created {
            // 删除新建文件：上报「删掉了当前内容这么多行」，而不是这次编辑新增了多少行。
            diff_stats(&payload.file_path, current_text, b"")
        } else {
            recorded
                .map(|change| parse_changes(&change.changes))
                .filter(|changes: &Changes| {
                    changes.insertions > 0 || changes.deletions > 0 || !changes.hunks.is_empty()
                })
                .map(|changes| DiffStats {
                    files_changed: vec![payload.file_path.clone()],
                    insertions: changes.insertions,
                    deletions: changes.deletions,
                })
                .unwrap_or_else(|| {
                    diff_stats(&payload.file_path, current_text, backup_content.as_slice())
                })
        };
        Ok(EffectRollbackReport {
            rolled_back: 1,
            skipped: 0,
            checkpoint_reason: None,
            checkpoint_step_id: None,
            diff_stats: Some(stats),
        })
    }

    /// 轮内检查点：文件历史已经是逐条落库的事实，没有需要收敛的状态，因此是纯空操作。
    ///
    /// 这里**不**发布 `file-history/updated`：检查点由每个轮次收口（`LoopStage::TurnEnd`）触发，
    /// 与这一轮是否改过文件无关，在检查点发布会让纯问答、只读工具的轮次也广播一次「文件历史变了」。
    /// 事件只在文件历史真正变化时发布——编辑落库（`FileBackup::record_completion`）与回退成功
    /// （`BackupService::rollback`）。
    fn checkpoint(&self, session_id: &SessionId, _ctx: &CheckpointCtx) -> Result<(), HistoryError> {
        tracing::debug!(
            target: LOG_TARGET,
            session_id = session_id.as_str(),
            "file_backup_checkpoint_noop"
        );
        Ok(())
    }

    /// 会话恢复钩子：恢复会话**不**恢复文件历史（设计口径），因此空操作。
    fn restore(&self, _session_id: &SessionId) -> Result<(), HistoryError> {
        Ok(())
    }
}

// TODO(file-backup): CLI `--rewind-files <user-message-id>` 未实现——需要把工作区文件回滚到目标
// 消息时点（按会话消息下标与 SQLite 记录批量调用 rollback），需配合 `--sessions` 入口。
