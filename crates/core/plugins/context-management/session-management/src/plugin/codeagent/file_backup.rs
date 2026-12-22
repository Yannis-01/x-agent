//! `file-backup` 的 Cordis 适配入口：把 [`FileBackup`] 绑定进 `FileBackupService`、订阅工具完成
//! 事件建立文件变更记录、把 `session-management/file-history/updated` 映射到事件总线，并注册文件视图查询的 HTTP
//! 端点。
//!
//! 服务类型由共享契约层定义，本 crate 只负责生命周期：`prepare` 透传配置 → `inject` 声明
//! `SessionHistoryService` / `SessionService` 必选依赖与 `HttpServerService` 可选依赖 → `apply`
//! 打开文件历史数据库、注册变更服务、订阅事件、注册路由并发布服务；调用方只依赖契约层即可按
//! `FileBackupService::NAME` 解析。
//!
//! 两条编辑来源都订阅，业务侧按 `(session_id, tool_use_id)` 去重：
//!
//! - `tool.execute.result`（`ToolResultEvent`）：工具运行时真实发布的结果事件，是当前运行时的
//!   实际来源；
//! - `PostToolUse`（`PostToolUseHook`）：契约要求的 hook 事件；hook-management 目前仍直接在内部
//!   执行 hook 引擎、尚未 `emit` 该事件，订阅先就位。
//!
//! 数据库打不开按**插件错误**处理（fail-fast）：拿不到文件历史服务的 session-history 会在回退时
//! 静默跳过文件恢复，启动期暴露比运行期丢数据更安全。订阅处理失败只记 warn，不阻塞工具执行。

use std::convert::Infallible;
use std::io;
use std::sync::Arc;

use crate::codeagent::event_envelope::public_envelope_for;
use agent_plugin_http::{ApiError, HttpRegistrar, Json, Method, Path, Query};
use configuration_and_feature_flags_contracts::services::SettingsProvider;
use context_management_contracts::session::file_backup::{
    FileBackupApi, FileHistoryError, FileHistoryUpdatedPayload, SessionFile,
};
use context_management_contracts::session::service::file_backup::FileHistoryUpdatedEvent;
use context_management_contracts::session::service::{
    FileBackupService, SessionHistoryService, SessionService,
};
use context_management_contracts::{SessionId, validate_session_id};
use cordis_plugin_sdk::{
    Context, Event, InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, ResourceError,
    Service,
};
use core_runtime_services::http_server::HttpServerService;
use core_wire::requests::session::{
    SessionFilesPath, SessionTurnDiffSummaryPath, SessionTurnDiffsPath, SessionTurnDiffsQuery,
};
use core_wire::responses::session::{
    SessionFile as WireSessionFile, SessionFilesResponse, TurnDiffArray, TurnDiffArrayValueItem,
    TurnDiffArrayValueItemFilesItem, TurnDiffArrayValueItemFilesItemHunksItem,
    TurnDiffArrayValueItemStats, TurnDiffSummaryArray, TurnDiffSummaryArrayValueItem,
    TurnDiffSummaryArrayValueItemStats,
};
use git_contracts::GitService;
use hook_management_contracts::services::PostToolUseHook;
use tool_execution_contracts::services::tool_runtime::{ToolResultEvent, ToolResultNotice};

use super::session_view::ensure_session_open;
use crate::codeagent::file_backup::{
    FileBackup, FileBackupConfig, FileBackupEvents, FileHistoryStore, epoch_ms_to_iso8601,
    read_settings, resolve_backup_root_with_settings,
};

/// 日志 target。
const LOG_TARGET: &str = "codeagent_file_backup";

/// `file-backup` 插件的装配错误。
#[derive(Debug, thiserror::Error)]
pub enum FileBackupPluginError {
    /// Cordis 资源登记失败。
    #[error("file-backup resource registration failed")]
    Resource(#[from] ResourceError),
    /// 依赖的会话历史服务不可用。
    #[error("file-backup dependency unavailable")]
    Dependency(#[from] cordis_plugin_sdk::ServiceLookupError),
    /// 向 session-history 注册 file 变更服务失败。
    #[error("file-backup backup service registration failed")]
    Registration(String),
    /// HTTP 端点注册失败。
    #[error("file-backup http registration failed")]
    Http(#[from] io::Error),
    /// 数据库打不开：不携带路径（本机绝对路径不进日志/错误串）。
    #[error("file-backup history database unavailable")]
    Database,
}

/// `file-backup` 插件的 Cordis 入口。
pub struct FileBackupPlugin;

impl Plugin for FileBackupPlugin {
    type Config = FileBackupConfig;
    type Input = FileBackupConfig;
    type PrepareError = Infallible;
    type ApplyError = FileBackupPluginError;

    fn name(&self) -> &str {
        FileBackupService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        // 文件历史要按会话消息定位编辑、按 user 消息分轮，并把「回滚文件」登记进 session-history。
        // 设置服务可选：它在场时读取 `fileCheckpointingEnabled` 与备份目录键（后者在配置总表里
        // 没有条目，未注册，见 `codeagent::file_backup::settings` 的 BLOCKED 说明）。发布晚于本
        // 插件时框架会重启本插件，因此配置改动经重启生效。
        InjectSpec::none()
            .require::<SessionHistoryService>()
            .require::<SessionService>()
            .optional::<GitService>()
            .optional::<HttpServerService>()
            .optional::<SettingsProvider>()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let history = ctx.service_snapshot::<SessionHistoryService>()?;
        let session = ctx.service_snapshot::<SessionService>()?;
        // 设置服务在场时读用户级配置；缺席或读取失败按「未配置」处理（检查点开启、备份根目录
        // 回落到插件输入与环境变量）。
        let settings = match ctx.service_snapshot::<SettingsProvider>() {
            Ok(provider) => read_settings(&provider).await,
            Err(cordis_plugin_sdk::ServiceLookupError::Missing { .. }) => None,
            Err(error) => return Err(error.into()),
        };
        let db_path = config.resolve_db_path();
        let (backup_root, backup_root_source) = resolve_backup_root_with_settings(
            config.backup_root.as_deref(),
            settings.as_ref(),
            &db_path,
        );
        // 只记来源，不记路径（本机绝对路径不进日志）。
        agent_telemetry::event!(Debug, "file_backup_backup_root_resolved");
        tracing::debug!(
            target: LOG_TARGET,
            source = backup_root_source.as_str(),
            "file_backup_backup_root_resolved"
        );
        let store = FileHistoryStore::open(&db_path).map_err(|_| {
            // 诊断只记「打不开」，不带路径与存储层细节（本机绝对路径不进日志）。
            agent_telemetry::event!(Warn, "file_backup_database_open_failed");
            tracing::warn!(target: LOG_TARGET, "file_backup_database_open_failed");
            FileBackupPluginError::Database
        })?;
        let checkpointing = settings
            .as_ref()
            .and_then(|settings| settings.checkpointing_enabled);
        let backup = FileBackup::new(
            store,
            Arc::clone(&session),
            Arc::clone(&history),
            Arc::new(CordisFileBackupEvents {
                ctx: ctx.context().clone(),
            }),
        )
        .with_checkpointing(checkpointing)
        .with_backup_root(backup_root);
        // 注册到 session-history 的变更服务注册表，回退编排按 service_key="file" 分发到本服务。
        history
            .api
            .register_backup_service(Box::new(backup.clone()))
            .map_err(|error| FileBackupPluginError::Registration(format!("{error:?}")))?;
        mount_post_tool_use(&ctx, backup.clone())?;
        mount_tool_result(&ctx, backup.clone())?;
        let backup = Arc::new(backup);
        if let Ok(http) = ctx.service_snapshot::<HttpServerService>() {
            let registrar = http.registrar_for(&ctx)?;
            mount_http(&ctx, &registrar, Arc::clone(&backup), session)?;
            super::session_diff_http::register(
                &ctx,
                &registrar,
                Arc::clone(&backup),
                ctx.get::<SessionService>()?,
                match ctx.get::<GitService>() {
                    Ok(service) => Some(service),
                    Err(cordis_plugin_sdk::ServiceLookupError::Missing { .. }) => None,
                    Err(error) => return Err(error.into()),
                },
            )?;
        }
        ctx.provide(Arc::new(FileBackupService {
            api: Box::new((*backup).clone()),
        }))?;
        Ok(())
    }
}

/// 订阅 `PostToolUse`：识别 `Edit` / `Write` 建立文件变更记录。
///
/// 监听器只负责调用业务方法；失败按 warn 记录后照常返回 `Ok(())`，不阻塞工具执行。
fn mount_post_tool_use(ctx: &PluginRunContext, backup: FileBackup) -> Result<(), ResourceError> {
    ctx.on(Listener::<PostToolUseHook>::observer(move |_ctx, request| {
        let backup = backup.clone();
        async move {
            if backup.on_post_tool_use(request).await.is_err() {
                agent_telemetry::event!(Warn, "file_backup_post_tool_use_failed");
                tracing::warn!(
                    target: LOG_TARGET,
                    { "error.type" = "file_backup" },
                    "file_backup_post_tool_use_failed"
                );
            }
            Ok(())
        }
    })
    .options(ListenerOptions::global()))?;
    Ok(())
}

/// 订阅 `tool.execute.result`：工具运行时的结果事件，把调用映射成与 `PostToolUse` 相同的输入。
///
/// 真实运行时里工具结果走这条事件（`PostToolUse` 目前没有发布方）；业务侧按
/// `(session_id, tool_use_id)` 去重，两条来源同时到达也只落一行。
fn mount_tool_result(ctx: &PluginRunContext, backup: FileBackup) -> Result<(), ResourceError> {
    ctx.on(
        Listener::<ToolResultEvent>::observer(move |_ctx, notice: ToolResultNotice| {
            let backup = backup.clone();
            async move {
                if backup.on_tool_result(&notice.result).await.is_err() {
                    agent_telemetry::event!(Warn, "file_backup_tool_result_failed");
                    tracing::warn!(
                        target: LOG_TARGET,
                        { "error.type" = "file_backup" },
                        "file_backup_tool_result_failed"
                    );
                }
                Ok(())
            }
        })
        .options(ListenerOptions::global()),
    )?;
    Ok(())
}

/// 把 `session-management/file-history/updated` 端口映射到 Cordis 事件总线。
struct CordisFileBackupEvents {
    ctx: Context,
}

impl FileBackupEvents for CordisFileBackupEvents {
    fn history_updated(&self, session_id: &SessionId) {
        // 业务属性为空、会话 ID 写在外层：历史版本曾带全量状态副本导致事件膨胀（AR-FB-03）。
        if let Err(_publish) = self
            .ctx
            .emit::<FileHistoryUpdatedEvent>(public_envelope_for::<FileHistoryUpdatedEvent, _>(
                session_id,
                FileHistoryUpdatedPayload {},
            ))
        {
            agent_telemetry::event!(Warn, "file_backup_event_emit_failed");
            tracing::warn!(
                target: LOG_TARGET,
                event = FileHistoryUpdatedEvent::NAME,
                "error.type" = "publish",
                "file_backup_event_emit_failed"
            );
        }
    }
}

/// 注册的 API 版本前缀；两个版本的端点参数与响应格式相同。
const VERSIONS: [&str; 2] = ["/api/v1", "/api/v2"];

/// 把文件视图端点注册到当前运行代次的 HTTP 路由上：文件列表、轮次 diff 与轮次摘要，
/// V1 与 V2 各注册一次。
fn mount_http(
    ctx: &PluginRunContext,
    http: &HttpRegistrar,
    backup: Arc<FileBackup>,
    sessions: Arc<SessionService>,
) -> io::Result<()> {
    for prefix in VERSIONS {
        let files = format!("{prefix}/session/{{sessionID}}/files");
        let turn_diffs = format!("{prefix}/session/{{sessionID}}/turn-diffs");
        let turn_diff_summary = format!("{prefix}/session/{{sessionID}}/turn-diffs/summary");
        http.register(ctx, Method::GET, &files, {
            let backup = Arc::clone(&backup);
            let sessions = Arc::clone(&sessions);
            move |Path(SessionFilesPath { session_id }): Path<SessionFilesPath>| {
                let backup = Arc::clone(&backup);
                let sessions = Arc::clone(&sessions);
                async move { files_of(&backup, &sessions, session_id).await }
            }
        })?;
        http.register(ctx, Method::GET, &turn_diffs, {
            let backup = Arc::clone(&backup);
            let sessions = Arc::clone(&sessions);
            move |Path(SessionTurnDiffsPath { session_id }): Path<SessionTurnDiffsPath>,
                  Query(query): Query<SessionTurnDiffsQuery>| {
                let backup = Arc::clone(&backup);
                let sessions = Arc::clone(&sessions);
                async move {
                    let SessionTurnDiffsQuery {
                        from,
                        to,
                        directory: _,
                        workspace: _,
                    } = query;
                    let range = TurnRange::new(from, to).map_err(|detail| {
                        ApiError::invalid_request("session.invalid_request", detail)
                    })?;
                    turn_diffs_of(&backup, &sessions, session_id, false, range).await
                }
            }
        })?;
        http.register(ctx, Method::GET, &turn_diff_summary, {
            let backup = Arc::clone(&backup);
            let sessions = Arc::clone(&sessions);
            move |Path(SessionTurnDiffSummaryPath { session_id }): Path<
                SessionTurnDiffSummaryPath,
            >| {
                let backup = Arc::clone(&backup);
                let sessions = Arc::clone(&sessions);
                async move {
                    turn_diffs_of(&backup, &sessions, session_id, true, TurnRange::default()).await
                }
            }
        })?;
    }
    Ok(())
}

/// `GET /session/{sessionID}/files`：`{ files: [{ filePath, size, lastReadAt }] }`。
async fn files_of(
    backup: &FileBackup,
    sessions: &SessionService,
    session_id: String,
) -> Result<Json<SessionFilesResponse>, ApiError> {
    let session_id = parse_session_id(&session_id)?;
    ensure_session_open(sessions, &session_id).await?;
    let files = backup
        .get_session_files(&session_id)
        .map_err(file_error)?
        .into_iter()
        .map(wire_session_file)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Json(SessionFilesResponse { files }))
}

fn wire_session_file(file: SessionFile) -> Result<WireSessionFile, ApiError> {
    Ok(WireSessionFile {
        file_path: file.file_path.to_string_lossy().into_owned(),
        size: i64::try_from(file.size)
            .map_err(|_| ApiError::internal("session file size is out of range"))?,
        last_read_at: epoch_ms_to_iso8601(file.last_read_at),
    })
}

/// 无 Git 的项目沿用会话编辑记录。Git 查询失败时不得以该结果冒充工作树差异。
pub(super) fn history_diff(
    backup: &FileBackup,
    session_id: &SessionId,
    include_patch: bool,
) -> Result<Vec<core_wire::responses::session::SnapshotFileDiff>, ApiError> {
    let turns = backup.get_turn_diffs(session_id).map_err(file_error)?;
    // 先按路径聚合，再投影成线上结构：同一个文件跨轮出现时累加增删行数并拼接 patch。
    let mut aggregates: Vec<FilePatch> = Vec::new();
    for turn in turns {
        for file in turn.files {
            let path = file.file_path.to_string_lossy().into_owned();
            let patch = if include_patch {
                hunks_patch(&path, &file.hunks)
            } else {
                String::new()
            };
            match aggregates
                .iter_mut()
                .find(|aggregate| aggregate.path == path)
            {
                Some(aggregate) => {
                    aggregate.additions = aggregate.additions.saturating_add(file.insertions);
                    aggregate.deletions = aggregate.deletions.saturating_add(file.deletions);
                    aggregate.patch.push_str(&patch);
                }
                None => aggregates.push(FilePatch {
                    path,
                    additions: file.insertions,
                    deletions: file.deletions,
                    is_new_file: file.is_new_file,
                    patch,
                }),
            }
        }
    }
    use core_wire::responses::session::{SessionChangedFileStatus, SnapshotFileDiff};
    Ok(aggregates
        .into_iter()
        .map(|file| SnapshotFileDiff {
            file: file.path.clone(),
            path: file.path,
            status: if file.is_new_file {
                SessionChangedFileStatus::Added
            } else {
                SessionChangedFileStatus::Modified
            },
            additions: Some(f64::from(file.additions)),
            deletions: Some(f64::from(file.deletions)),
            lines_added: Some(f64::from(file.additions)),
            lines_removed: Some(f64::from(file.deletions)),
            is_new_file: Some(file.is_new_file),
            is_untracked: Some(false),
            is_binary: Some(false),
            is_large_file: Some(false),
            is_truncated: Some(false),
            patch: include_patch.then_some(file.patch),
        })
        .collect())
}

/// 会话 diff 里一个文件的聚合中间态。
struct FilePatch {
    path: String,
    additions: u32,
    deletions: u32,
    is_new_file: bool,
    patch: String,
}

/// `GET /session/{sessionID}/turn-diffs[/summary]`：按 user 消息分轮的 diff；摘要模式不带
/// `files`/`hunks`（轻量视图）。
async fn turn_diffs_of(
    backup: &FileBackup,
    sessions: &SessionService,
    session_id: String,
    summary_only: bool,
    range: TurnRange,
) -> Result<Json<serde_json::Value>, ApiError> {
    let session_id = parse_session_id(&session_id)?;
    ensure_session_open(sessions, &session_id).await?;
    let turns = backup.get_turn_diffs(&session_id).map_err(file_error)?;
    // HTTP 轮次从 1 开始。没有文件变更的轮次会被省略，不能按结果数组重新编号。
    let turns = turns
        .iter()
        .filter(|turn| range.contains(turn.summary.turn_index.saturating_add(1)))
        .map(|turn| ((turn.summary.turn_index + 1) as f64, turn));
    let value = if summary_only {
        let items: TurnDiffSummaryArray = turns
            .map(|(turn_index, turn)| TurnDiffSummaryArrayValueItem {
                turn_index,
                message_id: (!turn.summary.message_id.0.is_empty())
                    .then(|| turn.summary.message_id.0.clone()),
                user_prompt_preview: turn.summary.user_prompt_preview.clone(),
                timestamp: turn.summary.timestamp.clone(),
                stats: TurnDiffSummaryArrayValueItemStats {
                    files_changed: turn.summary.stats.files_changed.len() as f64,
                    lines_added: f64::from(turn.summary.stats.insertions),
                    lines_removed: f64::from(turn.summary.stats.deletions),
                },
            })
            .collect();
        serde_json::to_value(items)
    } else {
        let items: TurnDiffArray = turns
            .map(|(turn_index, turn)| TurnDiffArrayValueItem {
                turn_index,
                message_id: (!turn.summary.message_id.0.is_empty())
                    .then(|| turn.summary.message_id.0.clone()),
                user_prompt_preview: turn.summary.user_prompt_preview.clone(),
                timestamp: turn.summary.timestamp.clone(),
                files: turn
                    .files
                    .iter()
                    .map(|file| TurnDiffArrayValueItemFilesItem {
                        file_path: file.file_path.to_string_lossy().into_owned(),
                        is_new_file: file.is_new_file,
                        lines_added: f64::from(file.insertions),
                        lines_removed: f64::from(file.deletions),
                        hunks: file
                            .hunks
                            .iter()
                            .map(|hunk| TurnDiffArrayValueItemFilesItemHunksItem {
                                old_start: f64::from(hunk.old_start),
                                old_lines: f64::from(hunk.old_line_count),
                                new_start: f64::from(hunk.new_start),
                                new_lines: f64::from(hunk.new_line_count),
                                lines: hunk.lines.clone(),
                            })
                            .collect(),
                    })
                    .collect(),
                stats: TurnDiffArrayValueItemStats {
                    files_changed: turn.summary.stats.files_changed.len() as f64,
                    lines_added: f64::from(turn.summary.stats.insertions),
                    lines_removed: f64::from(turn.summary.stats.deletions),
                },
            })
            .collect();
        serde_json::to_value(items)
    }
    .map_err(|error| ApiError::internal(format!("serialize turn diffs failed: {error}")))?;
    Ok(Json(value))
}

/// HTTP 轮次范围（1 起始闭区间）；缺省表示不限。
#[derive(Clone, Copy, Default)]
struct TurnRange {
    from: Option<u64>,
    to: Option<u64>,
}

impl TurnRange {
    fn new(from: Option<i64>, to: Option<i64>) -> Result<Self, &'static str> {
        let from = from.map(Self::bound).transpose()?;
        let to = to.map(Self::bound).transpose()?;
        if matches!((from, to), (Some(from), Some(to)) if from > to) {
            return Err("from must not exceed to");
        }
        Ok(Self { from, to })
    }

    fn bound(value: i64) -> Result<u64, &'static str> {
        u64::try_from(value)
            .ok()
            .filter(|value| *value >= 1_u64)
            .ok_or("turn range bounds must be at least 1")
    }

    fn contains(self, turn_number: usize) -> bool {
        let turn_number = u64::try_from(turn_number).unwrap_or(u64::MAX);
        self.from.is_none_or(|from| turn_number >= from)
            && self.to.is_none_or(|to| turn_number <= to)
    }
}

/// 把一条文件在本会话的 hunk 拼成 unified diff 形态的 patch 文本。
fn hunks_patch(
    path: &str,
    hunks: &[context_management_contracts::session::file_backup::DiffHunk],
) -> String {
    if hunks.is_empty() {
        return String::new();
    }
    let mut patch = format!("--- a/{path}\n+++ b/{path}\n");
    for hunk in hunks {
        patch.push_str(&format!(
            "@@ -{},{} +{},{} @@\n",
            hunk.old_start, hunk.old_line_count, hunk.new_start, hunk.new_line_count
        ));
        for line in &hunk.lines {
            patch.push_str(line);
            patch.push('\n');
        }
    }
    patch
}

/// 会话 ID 校验：形状不对按参数非法（400），不交给会话存储报「后端不可用」。
pub(super) fn parse_session_id(session_id: &str) -> Result<SessionId, ApiError> {
    let session_id = SessionId::from(session_id.to_owned());
    validate_session_id(&session_id)
        .map_err(|_| ApiError::invalid_request("session.invalid_request", "invalid session id"))?;
    Ok(session_id)
}

/// 业务错误 → 错误信封：会话不存在 404，其余按内部错误（不回显存储细节）。
pub(super) fn file_error(error: FileHistoryError) -> ApiError {
    match error {
        FileHistoryError::SessionNotFound => {
            ApiError::not_found("session.not_found", "session not found")
        }
        FileHistoryError::Io(_) | FileHistoryError::OriginFileChanged => {
            ApiError::internal("file history unavailable")
        }
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/plugin/codeagent/file_backup.rs"]
mod tests;
