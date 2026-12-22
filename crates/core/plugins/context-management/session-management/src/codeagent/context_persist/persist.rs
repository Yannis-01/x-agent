//! 大结果落盘处理链：预处理、阈值判定、媒体落盘、预览替换与状态更新。
//!
//! 入口是把 `PostToolUse` 的 hook 请求映射成 [`ToolResultPersistRequest`]，处理链为
//! 预处理 → 阈值 → 落盘 → `generate_preview` → 目录总量控制 → 回执。
//!
//! # 预处理分支
//!
//! 1. 空内容替换为 `(<tool_name> completed with no output)`（替换后必然低于阈值，不落盘）；
//! 2. 含 image 块直接跳过（`skip_reason = image_block`）；
//! 3. 其余非 text 块不可落盘，返回 `failure_stage = serialize` 的失败回执；
//! 4. 正文长度不超过 `min(声明值, 10_000)` 时跳过（`skip_reason = below_threshold`）；
//! 5. 工具声明 `maxResultSizeChars = Infinity` 时豁免（payload 里该字段显式为 `null`）。
//!
//! 孤立代理对清洗在 Rust 侧不需要：`String` 与 `serde_json::Value` 都只承载合法 UTF-8，
//! 解析阶段就不会产生孤立代理对（设计稿把这一步归 tools 编排侧，见 AR-TP-P05）。
//!
//! # 回执
//!
//! 处理链返回 [`PersistenceOutcome`]：`Persisted` 带回预览块所需字段，`Skipped` 表示按规则
//! 不落盘，`Failed` 表示调用方应降级保留原文。
//!
//! 运行时入口是 `turn` 模块的轮末扫描（`AfterTurnEnd` + `PostToolUse`，以会话消息视图为权威
//! 来源）；本模块的单结果处理链 [`ContextPersist::on_tool_result`] 保留给单条结果的直接调用与
//! 单元测试，两条路径共用阈值、预览与预览块格式。

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Instant;

use context_management_contracts::SessionId;
use context_management_contracts::ToolCallId;
use context_management_contracts::context::context_persist::{
    EnforceMaxTotalSizeResult, PersistOrigin, PersistSkipReason, PersistSource,
    PersistToolResultError, PersistedToolResult, PersistenceOutcome,
};
use context_management_contracts::session::service::SessionMediaService;
use context_management_contracts::session::session_media::MediaMeta;
use hook_management_contracts::ExecuteCodeAgentHookRequest;
use serde_json::Value;

use super::LOG_TARGET;
use super::PERSISTENCE_THRESHOLD;
use super::budget::{
    self, BudgetEnforcementStats, MessageGroup, collect_candidates_by_message,
    get_per_message_budget_limit, summarize_plan,
};
use super::media;
use super::preview::{Preview, generate_preview, utf16_len};
use super::state::ContentReplacementState;

/// 落盘预览块的开头标记；预算候选按它排除已压缩内容。
pub const PERSISTED_OUTPUT_PREFIX: &str = "<persisted-output>";

/// 订阅的 hook 事件名（`hook_management_contracts::services::PostToolUseHook`）。
const POST_TOOL_USE_EVENT: &str = "PostToolUse";
/// hook 载荷里的工具名字段。
const FIELD_TOOL_NAME: &str = "tool_name";
/// hook 载荷里的工具调用 ID 字段（落盘文件名成分，不是工具名）。
const FIELD_TOOL_USE_ID: &str = "tool_use_id";
/// hook 载荷里的工具结果字段（文本、块数组或结构化 JSON）。
const FIELD_TOOL_RESPONSE: &str = "tool_response";
/// hook 载荷里的工具声明结果上限字段；显式 `null` 表示 Infinity 豁免。
const FIELD_DECLARED_MAX: &str = "declared_max_result_size_chars";

/// hook 载荷缺少落盘必需字段。
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum HookPayloadError {
    /// 载荷没有 `tool_name`。
    #[error("hook payload has no tool_name")]
    MissingToolName,
    /// 载荷没有 `tool_use_id`。
    #[error("hook payload has no tool_use_id")]
    MissingToolUseId,
    /// 请求没有 `session_id`。
    #[error("hook request has no session_id")]
    MissingSessionId,
}

/// 一次单结果落盘的输入。
///
/// 形状对齐设计稿 `tools.tool_result.persist` 的 payload（`source` / `origin` 也一并承载），
/// 以便事件接入后直接替换入口。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ToolResultPersistRequest {
    /// 结果所属会话。
    pub session_id: String,
    /// 工具调用 ID（落盘文件名成分）。
    pub tool_use_id: ToolCallId,
    /// 工具名（只用于占位文本与遥测）。
    pub tool_name: String,
    /// 工具结果原始内容：文本、块数组或结构化 JSON。
    pub content: Value,
    /// 工具声明的 `maxResultSizeChars`；`None` 表示 Infinity（豁免落盘）。
    pub declared_max_result_size_chars: Option<usize>,
    /// 落盘来源路径。
    pub source: PersistSource,
    /// 落盘来源入口。
    pub origin: PersistOrigin,
}

impl ToolResultPersistRequest {
    /// 从 `PostToolUse` 的 hook 请求映射输入。
    ///
    /// 不是 `PostToolUse`、或载荷没有工具结果时返回 `Ok(None)`；缺少 `tool_name` /
    /// `tool_use_id` / `session_id` 时返回错误，调用方只记 warn、不阻断工具执行。
    ///
    /// 载荷没有 `declared_max_result_size_chars` 字段时按协议缺省
    /// `DEFAULT_MAX_RESULT_SIZE_CHARS` 处理；字段存在且为 `null` 才表示 Infinity 豁免。
    /// 载荷不带来源入口信息，统一按编排路径（`orchestration`）归因；轮末扫描路径改为按工具名
    /// 归因（`mcp__` 前缀即 MCP）。
    pub fn from_hook_request(
        request: &ExecuteCodeAgentHookRequest,
    ) -> Result<Option<Self>, HookPayloadError> {
        if !request.hook_name.is_empty() && request.hook_name != POST_TOOL_USE_EVENT {
            return Ok(None);
        }
        if request.session_id.trim().is_empty() {
            return Err(HookPayloadError::MissingSessionId);
        }
        let tool_name = request
            .input
            .get(FIELD_TOOL_NAME)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .ok_or(HookPayloadError::MissingToolName)?;
        let tool_use_id = request
            .input
            .get(FIELD_TOOL_USE_ID)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .ok_or(HookPayloadError::MissingToolUseId)?;
        let Some(content) = request.input.get(FIELD_TOOL_RESPONSE) else {
            return Ok(None);
        };
        Ok(Some(Self {
            session_id: request.session_id.clone(),
            tool_use_id: ToolCallId::new(tool_use_id.to_owned()),
            tool_name: tool_name.to_owned(),
            content: content.clone(),
            declared_max_result_size_chars: declared_max_from(&request.input),
            source: PersistSource::SingleResult,
            origin: PersistOrigin::Orchestration,
        }))
    }
}

/// 从载荷读取工具声明的结果上限；缺失按协议缺省，显式 `null` 表示 Infinity。
fn declared_max_from(input: &Value) -> Option<usize> {
    match input.get(FIELD_DECLARED_MAX) {
        None => Some(budget::DEFAULT_MAX_RESULT_SIZE_CHARS),
        Some(Value::Null) => None,
        Some(value) => value
            .as_u64()
            .and_then(|value| usize::try_from(value).ok())
            .or(Some(budget::DEFAULT_MAX_RESULT_SIZE_CHARS)),
    }
}

/// 落盘阈值：`min(工具声明值, PERSISTENCE_THRESHOLD)`。
///
/// `None` 表示工具声明 Infinitely（Infinity）上限，返回 `usize::MAX`：任何正文都不会超过它，
/// 等价于豁免（判定前应先看 [`is_persistence_exempt`]）。
pub fn get_persistence_threshold(declared_max_result_size_chars: Option<usize>) -> usize {
    match declared_max_result_size_chars {
        Some(declared) => declared.min(PERSISTENCE_THRESHOLD),
        None => usize::MAX,
    }
}

/// 工具声明 `maxResultSizeChars = Infinity` 时豁免落盘（如 Read）。
pub fn is_persistence_exempt(declared_max_result_size_chars: Option<usize>) -> bool {
    declared_max_result_size_chars.is_none()
}

/// 预处理结果。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Preprocessed {
    /// 可落盘：正文与是否 JSON。
    Persistable {
        /// 落盘正文。
        text: String,
        /// 正文是否为 JSON。
        is_json: bool,
    },
    /// 空内容已替换为占位文本；占位文本低于阈值，不落盘。
    EmptyReplaced {
        /// 替换后的占位文本。
        replacement: String,
    },
    /// 含 image 块，不可落盘。
    ImageBlock,
    /// 正文未超过阈值。
    BelowThreshold,
    /// 工具声明 Infinity，豁免落盘。
    Exempted,
    /// 非 text 块不可落盘（`failure_stage = serialize`）。
    NotPersistable(PersistToolResultError),
}

/// 解析后的工具结果内容。
enum ParsedContent {
    /// 纯文本。
    Text(String),
    /// 结构化 JSON（按紧凑 JSON 落盘）。
    Json(Value),
    /// 内容块数组。
    Blocks(Vec<ResultBlock>),
}

/// 内容块。
enum ResultBlock {
    /// 文本块。
    Text(String),
    /// 图片块。
    Image,
    /// 其余块类型（不可落盘）。
    NonText,
}

/// 预处理：空内容替换、图片块跳过、非文本块拒绝、阈值判定。
pub fn preprocess_tool_result(
    tool_name: &str,
    content: &Value,
    declared_max_result_size_chars: Option<usize>,
) -> Preprocessed {
    if is_persistence_exempt(declared_max_result_size_chars) {
        return Preprocessed::Exempted;
    }
    let (text, is_json) = match parse_content(content) {
        ParsedContent::Text(text) => (text, false),
        ParsedContent::Json(value) => (serde_json::to_string(&value).unwrap_or_default(), true),
        ParsedContent::Blocks(blocks) => {
            if blocks
                .iter()
                .any(|block| matches!(block, ResultBlock::Image))
            {
                return Preprocessed::ImageBlock;
            }
            if blocks
                .iter()
                .any(|block| matches!(block, ResultBlock::NonText))
            {
                return Preprocessed::NotPersistable(PersistToolResultError {
                    failure_stage: "serialize",
                    errno: None,
                    retryable: true,
                });
            }
            let texts: Vec<&str> = blocks
                .iter()
                .filter_map(|block| match block {
                    ResultBlock::Text(text) => Some(text.as_str()),
                    ResultBlock::Image | ResultBlock::NonText => None,
                })
                .collect();
            (texts.join("\n"), false)
        }
    };
    if text.trim().is_empty() {
        return Preprocessed::EmptyReplaced {
            replacement: no_output_message(tool_name),
        };
    }
    let threshold = get_persistence_threshold(declared_max_result_size_chars);
    if utf16_len(&text) <= threshold {
        return Preprocessed::BelowThreshold;
    }
    Preprocessed::Persistable { text, is_json }
}

/// 空结果的占位文本。
pub fn no_output_message(tool_name: &str) -> String {
    format!("({tool_name} completed with no output)")
}

/// 把工具结果内容解析成文本 / JSON / 块数组。
fn parse_content(content: &Value) -> ParsedContent {
    match content {
        Value::String(text) => ParsedContent::Text(text.clone()),
        Value::Array(items) => ParsedContent::Blocks(items.iter().map(parse_block).collect()),
        Value::Null => ParsedContent::Text(String::new()),
        other => ParsedContent::Json(other.clone()),
    }
}

/// 解析单个内容块。
fn parse_block(value: &Value) -> ResultBlock {
    let Some(object) = value.as_object() else {
        return ResultBlock::NonText;
    };
    match object.get("type").and_then(Value::as_str) {
        Some("text") => match object.get("text").and_then(Value::as_str) {
            Some(text) => ResultBlock::Text(text.to_owned()),
            None => ResultBlock::NonText,
        },
        Some("image") => ResultBlock::Image,
        _ => ResultBlock::NonText,
    }
}

/// 生成 `<persisted-output>` 预览替换块：路径 + 原始大小 + 预览。
pub fn build_persisted_output(filepath: &str, original_chars: usize, preview: &Preview) -> String {
    let preview_chars = utf16_len(&preview.preview);
    let mut block = String::new();
    block.push_str(PERSISTED_OUTPUT_PREFIX);
    block.push('\n');
    block.push_str(&format!(
        "Output too large ({original_chars} characters). Full output saved to: {filepath}\n"
    ));
    block.push_str(&format!("Preview (first {preview_chars} characters):\n"));
    block.push_str(&preview.preview);
    block.push('\n');
    if preview.has_more {
        block.push_str("...\n");
    }
    block.push_str("</persisted-output>");
    block
}

/// 生成不带预览的 `<persisted-output>` 引用块：只有原始大小与路径。
///
/// 超限恢复后紧接着就要压缩，预览没有意义，只会占上下文。
pub fn build_persisted_reference(filepath: &str, original_chars: usize) -> String {
    format!(
        "{PERSISTED_OUTPUT_PREFIX}\nOutput too large ({original_chars} characters). Full output saved to: {filepath}\n</persisted-output>"
    )
}

/// 生成图片的 `<persisted-output>` 引用块：媒体类型、字节数与路径。
pub fn build_persisted_image_reference(mime_type: &str, bytes: usize, filepath: &str) -> String {
    format!(
        "{PERSISTED_OUTPUT_PREFIX}\nImage ({mime_type}, {bytes} bytes). Full image saved to: {filepath}\n</persisted-output>"
    )
}

/// `context-persist` 的业务实例。
#[derive(Clone)]
pub struct ContextPersist {
    /// 会话媒体服务（缺席时落盘不可用，降级保留原文）。
    media: Option<Arc<SessionMediaService>>,
    /// 会话服务（缺席时无法把预览写回消息视图，只做单结果落盘）。
    session: Option<Arc<context_management_contracts::session::service::SessionService>>,
    /// 每会话替换状态。
    states: Arc<StdMutex<HashMap<String, ContentReplacementState>>>,
    /// 遥测 operation id 序列。
    operation_seq: Arc<AtomicU64>,
}

impl ContextPersist {
    /// 组装业务实例；媒体服务缺席时只做诊断与降级。
    pub fn new(media: Option<Arc<SessionMediaService>>) -> Self {
        Self {
            media,
            session: None,
            states: Arc::new(StdMutex::new(HashMap::new())),
            operation_seq: Arc::new(AtomicU64::new(0_u64)),
        }
    }

    /// 绑定会话服务：装配预览写回（`replace_message`）所需的会话视图与写入能力。
    pub fn with_session(
        mut self,
        session: Arc<context_management_contracts::session::service::SessionService>,
    ) -> Self {
        self.session = Some(session);
        self
    }

    /// 会话媒体服务；缺席时为 `None`。
    pub(crate) fn media_service(&self) -> Option<&Arc<SessionMediaService>> {
        self.media.as_ref()
    }

    /// 会话服务；未绑定时为 `None`。
    pub(crate) fn session_service(
        &self,
    ) -> Option<&Arc<context_management_contracts::session::service::SessionService>> {
        self.session.as_ref()
    }

    /// 用视图重建的替换状态初始化会话（已存在时保留既有状态）。
    pub(crate) fn ensure_state(
        &self,
        session_id: &str,
        messages: &[context_management_contracts::session::Message],
    ) {
        let mut states = self.lock_states();
        states
            .entry(session_id.to_owned())
            .or_insert_with(|| ContentReplacementState::from_view(session_id.to_owned(), messages));
    }

    /// 读取并修改某会话的替换状态。
    pub(crate) fn with_state_mut<R>(
        &self,
        session_id: &str,
        mutate: impl FnOnce(&mut ContentReplacementState) -> R,
    ) -> Option<R> {
        let mut states = self.lock_states();
        states.get_mut(session_id).map(mutate)
    }

    /// 媒体服务是否可用。
    pub fn media_available(&self) -> bool {
        self.media.is_some()
    }

    /// 向媒体服务注册工具结果落盘的 1 GiB 空间策略；返回媒体服务是否可用。
    pub async fn register_capacity_control(&self) -> Result<bool, PersistToolResultError> {
        let Some(media_service) = &self.media else {
            // 媒体服务缺席（可选依赖）时落盘不可用：按设计降级保留原文。
            agent_telemetry::event!(Warn, "context_persist_media_service_unavailable");
            tracing::warn!(
                target: LOG_TARGET,
                "context_persist_media_service_unavailable"
            );
            return Ok(false);
        };
        media::register_capacity_control(media_service).await?;
        Ok(true)
    }

    /// 读取某会话的替换状态快照。
    pub fn snapshot_state(&self, session_id: &str) -> ContentReplacementState {
        let states = self.lock_states();
        states
            .get(session_id)
            .cloned()
            .unwrap_or_else(|| ContentReplacementState::new(session_id))
    }

    /// 会话关闭或删除：丢弃该会话的内存替换状态。
    pub fn forget_session(&self, session_id: &str) {
        self.lock_states().remove(session_id);
    }

    /// 单结果落盘处理链。
    pub async fn on_tool_result(&self, request: ToolResultPersistRequest) -> PersistenceOutcome {
        let operation = self.next_operation_id();
        match preprocess_tool_result(
            &request.tool_name,
            &request.content,
            request.declared_max_result_size_chars,
        ) {
            Preprocessed::Persistable { text, is_json } => {
                self.persist_text(operation, request, text, is_json).await
            }
            Preprocessed::Exempted => PersistenceOutcome::Skipped {
                reason: PersistSkipReason::Exempted,
            },
            Preprocessed::EmptyReplaced { replacement } => {
                agent_telemetry::event!(
                    Debug,
                    "context_persist_empty_result_replaced",
                    session_id = request.session_id.as_str(),
                );
                tracing::debug!(
                    target: LOG_TARGET,
                    session_id = request.session_id.as_str(),
                    operation_id = operation.as_str(),
                    tool_name = request.tool_name.as_str(),
                    replacement_chars = utf16_len(&replacement),
                    "context_persist_empty_result_replaced"
                );
                emit_budget_skipped(
                    &operation,
                    &request,
                    PersistSkipReason::BelowThreshold,
                    0_usize,
                );
                PersistenceOutcome::Skipped {
                    reason: PersistSkipReason::BelowThreshold,
                }
            }
            Preprocessed::ImageBlock => {
                emit_budget_skipped(&operation, &request, PersistSkipReason::ImageBlock, 0_usize);
                PersistenceOutcome::Skipped {
                    reason: PersistSkipReason::ImageBlock,
                }
            }
            Preprocessed::BelowThreshold => {
                emit_budget_skipped(
                    &operation,
                    &request,
                    PersistSkipReason::BelowThreshold,
                    0_usize,
                );
                PersistenceOutcome::Skipped {
                    reason: PersistSkipReason::BelowThreshold,
                }
            }
            Preprocessed::NotPersistable(error) => {
                emit_persist_failed(&operation, &request, 0_usize, &error);
                PersistenceOutcome::Failed(error)
            }
        }
    }

    /// 落盘正文：写媒体、生成预览、更新替换状态并触发目录总量控制。
    async fn persist_text(
        &self,
        operation: String,
        request: ToolResultPersistRequest,
        text: String,
        is_json: bool,
    ) -> PersistenceOutcome {
        let result_chars = utf16_len(&text);
        let threshold = get_persistence_threshold(request.declared_max_result_size_chars);
        emit_persist_started(&operation, &request, result_chars, threshold);
        let Some(media_service) = &self.media else {
            // 媒体服务缺席（可选依赖）时落盘不可用：按设计降级保留原文。
            agent_telemetry::event!(
                Warn,
                "context_persist_media_service_unavailable",
                session_id = request.session_id.as_str(),
            );
            tracing::warn!(
                target: LOG_TARGET,
                session_id = request.session_id.as_str(),
                operation_id = operation.as_str(),
                "context_persist_media_service_unavailable"
            );
            let error = PersistToolResultError {
                failure_stage: "write_file",
                errno: None,
                retryable: true,
            };
            emit_persist_failed(&operation, &request, result_chars, &error);
            return PersistenceOutcome::Failed(error);
        };
        let started = Instant::now();
        let session_id = SessionId::new(request.session_id.as_str());
        match media::store_tool_result(media_service, &session_id, text.as_bytes()).await {
            Ok(path) => {
                let preview = generate_preview(&text);
                let replacement = build_persisted_output(&path.0, result_chars, &preview);
                self.with_state(&request.session_id, |state| {
                    state.record_replacement(request.tool_use_id.clone(), replacement);
                });
                let persisted = PersistedToolResult {
                    filepath: path.0,
                    original_size: text.len(),
                    is_json,
                    preview: preview.preview,
                    has_more: preview.has_more,
                };
                emit_persist_completed(
                    &operation,
                    &request,
                    result_chars,
                    &persisted,
                    elapsed_ms(started),
                );
                match self.enforce_total_size().await {
                    Ok(Some(result)) => {
                        emit_total_cap_enforced(&request.session_id, request.source, &result)
                    }
                    Ok(None) => {}
                    Err(error) => {
                        agent_telemetry::event!(
                            Warn,
                            "context_persist_total_size_control_failed",
                            session_id = request.session_id.as_str(),
                        );
                        tracing::warn!(
                            target: LOG_TARGET,
                            session_id = request.session_id.as_str(),
                            operation_id = operation.as_str(),
                            failure_stage = error.failure_stage,
                            errno = error.errno.as_deref().unwrap_or("none"),
                            "context_persist_total_size_control_failed"
                        )
                    }
                }
                PersistenceOutcome::Persisted(persisted)
            }
            Err(error) => {
                emit_persist_failed(&operation, &request, result_chars, &error);
                PersistenceOutcome::Failed(error)
            }
        }
    }

    /// 目录总量控制：先测量、再让媒体空间策略执行、再测量，返回差值。
    ///
    /// `Ok(None)` 表示未超限（或媒体服务缺席）；只有总量真的下降才返回 `Some`，调用方据此
    /// 发 `tool_result.storage.total_cap_enforced`。
    pub async fn enforce_total_size(
        &self,
    ) -> Result<Option<EnforceMaxTotalSizeResult>, PersistToolResultError> {
        let Some(media_service) = &self.media else {
            return Ok(None);
        };
        let before = media::list_tool_results(media_service).await?;
        let chars_before = total_bytes(&before);
        let started = Instant::now();
        media::register_capacity_control(media_service).await?;
        let after = media::list_tool_results(media_service).await?;
        let chars_after = total_bytes(&after);
        if before.len() == after.len() && chars_before == chars_after {
            return Ok(None);
        }
        let files_touched =
            u32::try_from(before.len().saturating_sub(after.len())).unwrap_or(u32::MAX);
        Ok(Some(EnforceMaxTotalSizeResult::new(
            files_touched,
            chars_before,
            chars_after,
            elapsed_ms(started),
        )))
    }

    /// 每消息预算执行（批量路径）。
    ///
    /// 三分区后把超预算组里最大的 fresh 落盘为预览，frozen / mustReapply 保留原样；全部 fresh
    /// 落盘失败也照常汇总并（在接线后）发 `tool_result.budget.enforced`。
    ///
    /// 消息组由调用方提供；轮末扫描路径直接在会话视图上做同等的预算裁剪。
    pub async fn enforce_message_budget(
        &self,
        session_id: &str,
        messages: &[super::budget::BudgetMessage],
        limit: Option<usize>,
        origin: PersistOrigin,
    ) -> BudgetEnforcementStats {
        let operation = self.next_operation_id();
        let limit = limit.unwrap_or_else(|| get_per_message_budget_limit(None));
        let groups = collect_candidates_by_message(messages);
        self.enforce_budget_groups(&operation, session_id, &groups, limit, origin)
            .await
    }

    /// 用已分好组的数据执行预算（供调用方自行分组后使用）。
    pub async fn enforce_budget_groups(
        &self,
        operation: &str,
        session_id: &str,
        groups: &[MessageGroup],
        limit: usize,
        origin: PersistOrigin,
    ) -> BudgetEnforcementStats {
        let state = self.snapshot_state(session_id);
        let plan = budget::plan_message_budget(groups, &state, limit);
        let mut stats = summarize_plan(groups, &plan);
        let outcomes =
            futures_util::future::join_all(plan.to_persist.iter().map(|(_, candidate)| {
                // 批量路径已由预算选好候选，不再按单结果阈值豁免，直接走落盘正文。
                let operation = self.next_operation_id();
                let request = ToolResultPersistRequest {
                    session_id: session_id.to_owned(),
                    tool_use_id: candidate.tool_use_id.clone(),
                    tool_name: candidate.tool_name.clone(),
                    content: Value::String(candidate.content.clone()),
                    declared_max_result_size_chars: Some(budget::DEFAULT_MAX_RESULT_SIZE_CHARS),
                    source: PersistSource::MessageBudget,
                    origin,
                };
                self.persist_text(operation, request, candidate.content.clone(), false)
            }))
            .await;
        let mut applied: Vec<(usize, usize)> = Vec::new();
        for (index, outcome) in outcomes.into_iter().enumerate() {
            let Some((_, candidate)) = plan.to_persist.get(index) else {
                continue;
            };
            match outcome {
                PersistenceOutcome::Persisted(_) => {
                    let replacement_chars = self.with_state(session_id, |state| {
                        state
                            .must_reapply(&candidate.tool_use_id)
                            .map(utf16_len)
                            .unwrap_or(0_usize)
                    });
                    applied.push((candidate.size(), replacement_chars));
                }
                PersistenceOutcome::Skipped { .. } | PersistenceOutcome::Failed(_) => {
                    stats.persist_failed_count += 1_usize;
                }
            }
        }
        let mut chars_after = stats.chars_before;
        for (original, replacement) in applied {
            chars_after = chars_after
                .saturating_sub(original)
                .saturating_add(replacement);
        }
        stats.chars_after = chars_after;
        emit_budget_enforced(session_id, operation, &stats);
        if let Err(error) = self.enforce_total_size().await {
            agent_telemetry::event!(
                Warn,
                "context_persist_total_size_control_failed",
                session_id = &session_id,
            );
            tracing::warn!(
                target: LOG_TARGET,
                session_id,
                operation_id = operation,
                failure_stage = error.failure_stage,
                errno = error.errno.as_deref().unwrap_or("none"),
                "context_persist_total_size_control_failed"
            );
        }
        stats
    }

    /// 读改写某会话的替换状态。
    fn with_state<R>(
        &self,
        session_id: &str,
        update: impl FnOnce(&mut ContentReplacementState) -> R,
    ) -> R {
        let mut states = self.lock_states();
        let state = states
            .entry(session_id.to_owned())
            .or_insert_with(|| ContentReplacementState::new(session_id));
        update(state)
    }

    /// 取状态表的锁；锁中毒时继续用内部值（状态是纯内存派生数据）。
    fn lock_states(&self) -> std::sync::MutexGuard<'_, HashMap<String, ContentReplacementState>> {
        self.states
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// 生成本次操作的遥测 operation id。
    fn next_operation_id(&self) -> String {
        let sequence = self.operation_seq.fetch_add(1_u64, Ordering::Relaxed) + 1_u64;
        format!("persist-{sequence}")
    }
}

/// 工具结果条目总字节数。
fn total_bytes(entries: &[MediaMeta]) -> u64 {
    entries
        .iter()
        .fold(0_u64, |sum, entry| sum.saturating_add(entry.size_bytes))
}

/// 粗略 token 估算：4 字符一个 token（只用于遥测，不参与判定）。
fn estimate_tokens(chars: usize) -> usize {
    chars.div_ceil(4_usize)
}

/// 短哈希：工具调用 ID 与落盘路径不直接进日志，只记前 8 字节的十六进制摘要。
fn hashed(value: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(value.as_bytes());
    digest
        .iter()
        .take(8_usize)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// `PersistSource` 的设计稿字符串。
fn source_name(source: PersistSource) -> &'static str {
    match source {
        PersistSource::SingleResult => "single_result",
        PersistSource::MessageBudget => "message_budget",
        PersistSource::DirectPersist => "direct_persist",
    }
}

/// `PersistOrigin` 的设计稿字符串。
fn origin_name(origin: PersistOrigin) -> &'static str {
    match origin {
        PersistOrigin::Orchestration => "orchestration",
        PersistOrigin::Mcp => "mcp",
    }
}

/// `PersistSkipReason` 的设计稿 `skip_reason` 字符串。
fn skip_reason_name(reason: PersistSkipReason) -> &'static str {
    match reason {
        PersistSkipReason::ImageBlock => "image_block",
        PersistSkipReason::BelowThreshold => "below_threshold",
        PersistSkipReason::Exempted => "exempted",
    }
}

/// 毫秒耗时。
fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// `tool_result.storage.persist.started`（debug）。
fn emit_persist_started(
    operation: &str,
    request: &ToolResultPersistRequest,
    result_chars: usize,
    threshold_chars: usize,
) {
    agent_telemetry::event!(
        Debug,
        "tool_result.storage.persist.started",
        session_id = request.session_id.as_str(),
    );
    tracing::debug!(
        target: LOG_TARGET,
        session_id = request.session_id.as_str(),
        operation_id = operation,
        tool_name = request.tool_name.as_str(),
        tool_use_id_hash = hashed(request.tool_use_id.as_str()).as_str(),
        result_chars,
        estimated_tokens = estimate_tokens(result_chars),
        threshold_chars,
        // PostToolUse 载荷不带模型窗口，这里按无模型回退值上报。
        // 单结果链拿不到模型窗口，按无模型回退值上报；轮末扫描路径按真实窗口计算。
        per_message_limit_chars = get_per_message_budget_limit(None),
        source = source_name(request.source),
        origin = origin_name(request.origin),
        "tool_result.storage.persist.started"
    );
}

/// `tool_result.storage.persist.completed`（info）。
fn emit_persist_completed(
    operation: &str,
    request: &ToolResultPersistRequest,
    result_chars: usize,
    persisted: &PersistedToolResult,
    duration_ms: u64,
) {
    agent_telemetry::event!(
        Info,
        "tool_result.storage.persist.completed",
        session_id = request.session_id.as_str(),
    );
    tracing::info!(
        target: LOG_TARGET,
        session_id = request.session_id.as_str(),
        operation_id = operation,
        tool_name = request.tool_name.as_str(),
        tool_use_id_hash = hashed(request.tool_use_id.as_str()).as_str(),
        result_chars,
        // 落盘正文与原始正文同字符数（预览只存在于回执与替换块里）。
        stored_chars = result_chars,
        path_hash = hashed(&persisted.filepath).as_str(),
        duration_ms,
        source = source_name(request.source),
        "tool_result.storage.persist.completed"
    );
}

/// `tool_result.storage.persist.failed`（warn）。
fn emit_persist_failed(
    operation: &str,
    request: &ToolResultPersistRequest,
    result_chars: usize,
    error: &PersistToolResultError,
) {
    agent_telemetry::event!(
        Warn,
        "tool_result.storage.persist.failed",
        session_id = request.session_id.as_str(),
    );
    tracing::warn!(
        target: LOG_TARGET,
        session_id = request.session_id.as_str(),
        operation_id = operation,
        tool_name = request.tool_name.as_str(),
        tool_use_id_hash = hashed(request.tool_use_id.as_str()).as_str(),
        result_chars,
        error_kind = error.errno.as_deref().unwrap_or("unknown"),
        failure_stage = error.failure_stage,
        retryable = error.retryable,
        source = source_name(request.source),
        "tool_result.storage.persist.failed"
    );
}

/// `tool_result.budget.skipped`（debug）：只登记 image_block / below_threshold。
fn emit_budget_skipped(
    operation: &str,
    request: &ToolResultPersistRequest,
    reason: PersistSkipReason,
    result_chars: usize,
) {
    agent_telemetry::event!(
        Debug,
        "tool_result.budget.skipped",
        session_id = request.session_id.as_str(),
    );
    tracing::debug!(
        target: LOG_TARGET,
        session_id = request.session_id.as_str(),
        operation_id = operation,
        tool_use_id_hash = hashed(request.tool_use_id.as_str()).as_str(),
        skip_reason = skip_reason_name(reason),
        result_chars,
        source = source_name(request.source),
        "tool_result.budget.skipped"
    );
}

/// `tool_result.storage.total_cap_enforced`（info）：只有真的移除了文件才记。
fn emit_total_cap_enforced(
    session_id: &str,
    source: PersistSource,
    result: &EnforceMaxTotalSizeResult,
) {
    agent_telemetry::event!(
        Info,
        "tool_result.storage.total_cap_enforced",
        session_id = &session_id,
    );
    tracing::info!(
        target: LOG_TARGET,
        session_id,
        files_touched = result.files_touched,
        chars_before = result.chars_before,
        chars_after = result.chars_after,
        duration_ms = result.duration_ms,
        source = source_name(source),
        "tool_result.storage.total_cap_enforced"
    );
}

/// `tool_result.budget.enforced`（info）：批量路径的汇总事件。
fn emit_budget_enforced(session_id: &str, operation: &str, stats: &BudgetEnforcementStats) {
    agent_telemetry::event!(
        Info,
        "tool_result.budget.enforced",
        session_id = &session_id
    );
    tracing::info!(
        target: LOG_TARGET,
        session_id,
        operation_id = operation,
        per_message_limit = stats.per_message_limit,
        fresh_size = stats.fresh_size,
        frozen_size = stats.frozen_size,
        skip_reasons = ?stats.skip_reasons,
        tool_counts = ?stats.tool_counts,
        chars_before = stats.chars_before,
        chars_after = stats.chars_after,
        messages_over_budget = stats.messages_over_budget,
        reapplied_count = stats.reapplied_count,
        persist_failed_count = stats.persist_failed_count,
        "tool_result.budget.enforced"
    );
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/context_persist/persist.rs"]
mod tests;
