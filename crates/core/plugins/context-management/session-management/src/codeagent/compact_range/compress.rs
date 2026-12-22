//! `range-compress` 工具：模型给出区间与摘要，插件把区间一次性替换成摘要消息。
//!
//! 与设计稿的「每次请求按 tool_use 重新演算投影」不同，这里在工具调用时一次性写入替换
//! （`SessionApi::replace_message` 的 `replace` op），之后的模型请求无需再扫描历史 tool_use。
//!
//! 区间端点取自模型看到的消息尾部 `<message-id>msg-N</message-id>` 标签，经 per-session
//! [引用状态](super::state::RangeState) 解析回会话消息标识；也接受原始消息标识作为回退。

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;

use context_management_contracts::ToolCatalogService;
use context_management_contracts::context::service::ContextTokenMeterService;
use context_management_contracts::session::service::SessionMetaService;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{
    ConversationMessage, ConversationMessageExt, Message, MessageBlock, MessageExt, MessageHead,
    MessageHeadExt, MessageId, MessageRange, MessageRevision, MessageWriteError,
    ReplaceMessageError,
};
use context_management_contracts::transcript::AppendReceipt;
use cordis_plugin_sdk::PluginRunContext;
use core_contracts::{ModelRef, SessionId};
use model_access_contracts::inference::ToolSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use tool_execution_contracts::{
    ToolBodyOutput, ToolDefinition, ToolExecution, ToolExecutor, ToolName, ToolRawOutput,
    ToolResult, ToolRuntimeError,
};
use uuid::Uuid;

use super::state::RangeState;
use crate::codeagent::context_token_meter::replacement::{
    ReplacementInput, apply_replacement_accounting,
};
use crate::codeagent::model_service;
use crate::codeagent::session::message_store::hash_message_id;
use crate::codeagent::session_meta_usage;

/// 工具名（用户指定；设计稿写作 `CompressRange`，改名只需改此常量）。
pub(crate) const RANGE_COMPRESS_TOOL_NAME: &str = "range-compress";

const LOG_TARGET: &str = "codeagent_compact_range";

/// 替换消息正文前缀：标识这是一条区间压缩摘要，而不是用户输入。
pub(crate) const COMPRESSED_BLOCK_HEADER: &str = "Compressed range\n";

/// 替换消息的元数据键：下游按它识别区间压缩摘要。
pub(crate) const COMPRESSED_MESSAGE_META: &str = "isCompressedRange";

/// 修订冲突时的重试次数与间隔：并发工具写入只影响提交，重读视图后区间仍按消息标识定位。
const COMMIT_RETRIES: usize = 3;
const COMMIT_RETRY_DELAY: Duration = Duration::from_millis(50);

/// 工具描述：同时承载模型侧用法说明（消息 id 标签从哪来、区间怎么给）。
const RANGE_COMPRESS_DESCRIPTION: &str = "Compress contiguous ranges of earlier conversation messages into \
summaries. Every user and assistant message ends with a `<message-id>msg-N</message-id>` tag; pass the tags of \
the first and last message of each range as startId and endId. Ranges must be inside the current context, must \
not overlap, must not split a tool call from its result, and must end before the message that issued this call. \
After the call the original messages are gone from the conversation and only the summaries remain.";

/// 工具输入：一次调用可替换多个不重叠的区间，每个区间产出一条替换消息。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct CompressRangeInput {
    /// 待替换的区间列表。
    pub ranges: Vec<RangeSpecInput>,
    /// 压缩主题（可选，仅回显给模型便于追溯）。
    #[serde(default)]
    pub topic: Option<String>,
}

/// 工具输入上限：防止模型用超多区间 / 超长摘要放大内存与写入。
pub(crate) const MAX_RANGES: usize = 16;
pub(crate) const MAX_SUMMARY_CHARS: usize = 4_000;
pub(crate) const MAX_TOPIC_CHARS: usize = 200;
const MAX_ID_CHARS: usize = 128;

/// 单个区间的输入。
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct RangeSpecInput {
    /// 区间起点消息标签。
    pub start_id: String,
    /// 区间终点消息标签。
    pub end_id: String,
    /// 替换后的摘要正文。
    pub summary: String,
}

/// 已校验、按写入顺序（起点倒序）排好的区间。
struct PlannedRange {
    /// 原始输入（重试时继续使用同一份标签与摘要）。
    spec: RangeSpecInput,
    /// 区间自身（按消息标识定位，写入时区间内其它消息的增删不影响它）。
    range: MessageRange,
    /// 视图内的起点位置，仅用于排序与非重叠校验。
    start_idx: usize,
    /// 视图内的终点位置，仅用于非重叠校验。
    end_idx: usize,
    /// 规划时目标消息的（标识 + 内容）快照：重试时内容变化则拒绝写入。
    fingerprint: Vec<(MessageId, String)>,
    /// 本次写入生成的摘要消息标识。
    summary_id: Option<MessageId>,
    /// 已写入 usage 锚点 meta 的摘要消息；替换时直接使用。
    summary_message: Option<Message>,
}

/// 进度：尚未提交的区间；`fingerprint` 在首次规划时记录。
struct PendingRange {
    spec: RangeSpecInput,
    fingerprint: Option<Vec<(MessageId, String)>>,
}

/// 已提交的区间回执。
struct CommittedRange {
    start_label: String,
    end_label: String,
    replaced: usize,
    summary_id: Option<MessageId>,
}

impl CommittedRange {
    fn from_planned(planned: &PlannedRange) -> Self {
        Self {
            start_label: planned.spec.start_id.clone(),
            end_label: planned.spec.end_id.clone(),
            replaced: planned.start_idx.abs_diff(planned.end_idx) + 1,
            summary_id: planned.summary_id.clone(),
        }
    }
}

/// `range-compress` 工具与消息 id 适配器的业务实现：持有运行上下文与引用状态。
pub(crate) struct CompactRange {
    run: PluginRunContext,
    state: Arc<RangeState>,
}

impl CompactRange {
    pub(crate) fn new(run: PluginRunContext, state: Arc<RangeState>) -> Self {
        Self { run, state }
    }

    /// 工具定义：输入 schema、执行器与结果描述。
    pub(crate) fn definition(self: &Arc<Self>) -> Result<ToolDefinition, ToolRuntimeError> {
        let name = ToolName::new(RANGE_COMPRESS_TOOL_NAME)?;
        let tool = Arc::clone(self);
        let executor_name = name.clone();
        let executor: ToolExecutor = Arc::new(move |execution: ToolExecution| {
            let tool = Arc::clone(&tool);
            let name = executor_name.clone();
            Box::pin(async move { tool.execute(name, execution).await })
        });
        Ok(ToolDefinition::new(
            name,
            RANGE_COMPRESS_DESCRIPTION,
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["ranges"],
                "properties": {
                    "ranges": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": MAX_RANGES,
                        "items": {
                            "type": "object",
                            "additionalProperties": false,
                            "required": ["startId", "endId", "summary"],
                            "properties": {
                                "startId": {
                                    "type": "string",
                                    "maxLength": MAX_ID_CHARS,
                                    "description": "Message tag of the first message to replace."
                                },
                                "endId": {
                                    "type": "string",
                                    "maxLength": MAX_ID_CHARS,
                                    "description": "Message tag of the last message to replace."
                                },
                                "summary": {
                                    "type": "string",
                                    "maxLength": MAX_SUMMARY_CHARS,
                                    "description": "Replacement summary that preserves the information the compressed messages carried."
                                }
                            }
                        }
                    },
                    "topic": {
                        "type": "string",
                        "maxLength": MAX_TOPIC_CHARS,
                        "description": "Optional short topic of this compression."
                    }
                }
            }),
            Vec::new(),
            None,
            executor,
            Arc::new(|raw: &ToolRawOutput| {
                let is_error =
                    raw.value().get("status").and_then(Value::as_str) != Some("compressed");
                Ok(ToolResult {
                    content: raw.value().to_string(),
                    structured: Some(raw.value().clone()),
                    is_error,
                    truncated: false,
                })
            }),
        )?)
    }

    async fn execute(
        &self,
        name: ToolName,
        execution: ToolExecution,
    ) -> Result<ToolBodyOutput, ToolRuntimeError> {
        let prepared = execution.prepared();
        let request = prepared.context().request();
        // 子 agent 不管理上下文、不分配 msg-N：直接拒绝。
        if is_subagent(request.identity.as_ref()) {
            return Ok(produced(rejected(
                "subagent_unsupported",
                "range compression is only available to the main agent",
            )));
        }
        let session_id = request
            .session_id
            .clone()
            .ok_or(ToolRuntimeError::Unavailable)?;
        let tool_message_id = request.tool_message_id.clone();
        let input: CompressRangeInput =
            serde_json::from_value(prepared.effective_arguments().clone()).map_err(|error| {
                ToolRuntimeError::InvalidInput {
                    name: name.clone(),
                    detail: error.to_string(),
                }
            })?;
        if input.ranges.is_empty() {
            return Ok(produced(rejected(
                "invalid_range",
                "ranges must contain at least one range",
            )));
        }
        if input.ranges.len() > MAX_RANGES {
            return Ok(produced(rejected(
                "invalid_range",
                format!("ranges must contain at most {MAX_RANGES} ranges"),
            )));
        }
        if input.ranges.iter().any(|range| {
            range.start_id.chars().count() > MAX_ID_CHARS
                || range.end_id.chars().count() > MAX_ID_CHARS
        }) {
            return Ok(produced(rejected(
                "invalid_range",
                format!("message ids must be at most {MAX_ID_CHARS} characters"),
            )));
        }
        if input.ranges.iter().any(|range| {
            range.summary.trim().is_empty() || range.summary.chars().count() > MAX_SUMMARY_CHARS
        }) {
            return Ok(produced(rejected(
                "invalid_range",
                format!("summary must be 1..={MAX_SUMMARY_CHARS} characters"),
            )));
        }
        if input
            .topic
            .as_deref()
            .is_some_and(|topic| topic.chars().count() > MAX_TOPIC_CHARS)
        {
            return Ok(produced(rejected(
                "invalid_range",
                format!("topic must be at most {MAX_TOPIC_CHARS} characters"),
            )));
        }
        let result = self
            .compress_range(&session_id, input, tool_message_id.as_deref())
            .await?;
        Ok(produced(result))
    }

    /// 校验全部区间并提交替换。
    ///
    /// 逐段写入：已成功的区间记录在回执里；修订冲突时只重试未提交区间，且要求目标消息内容
    /// 与首次规划一致（否则拒绝用旧摘要覆盖新内容）。仍有未提交区间时返回 `partial`，
    /// 让调用方知道哪些区间已经生效。
    async fn compress_range(
        &self,
        session_id: &SessionId,
        input: CompressRangeInput,
        tool_message_id: Option<&str>,
    ) -> Result<Value, ToolRuntimeError> {
        let mut committed: Vec<CommittedRange> = Vec::new();
        let mut pending: Vec<PendingRange> = input
            .ranges
            .iter()
            .cloned()
            .map(|spec| PendingRange {
                spec,
                fingerprint: None,
            })
            .collect();
        let mut last_failure: Option<Value> = None;
        let meter = self.run.service_snapshot::<ContextTokenMeterService>().ok();
        let model =
            model_service::session_model_or_transcript(&self.run.context().root(), session_id)
                .await;
        let tools = match model.as_ref() {
            Some(model) => self.tool_schemas(session_id, model).await,
            None => Vec::new(),
        };
        let static_usage = match self.run.service_snapshot::<SessionMetaService>() {
            Ok(meta) => session_meta_usage::read_static_usage(&meta, session_id).await,
            Err(_) => None,
        };
        for attempt in 0..=COMMIT_RETRIES {
            let view = self.session_messages(session_id).await?;
            let anchor = match call_anchor(&view.messages, tool_message_id) {
                Some(anchor) => anchor,
                None => {
                    return Ok(partial_or_error(
                        &committed,
                        rejected(
                            "invalid_range",
                            "the ranges must end before the message that issued this call",
                        ),
                    ));
                }
            };
            let labels: Vec<&str> = pending
                .iter()
                .flat_map(|pending_range| {
                    [
                        pending_range.spec.start_id.as_str(),
                        pending_range.spec.end_id.as_str(),
                    ]
                })
                .collect();
            let resolved = self.state.resolve_labels(session_id, &labels);
            let mut planned = Vec::with_capacity(pending.len());
            for pending_range in &mut pending {
                let (start_idx, end_idx) =
                    match self.locate_range(&view.messages, &resolved, &pending_range.spec, anchor)
                    {
                        Ok(range) => range,
                        Err(error) => return Ok(partial_or_error(&committed, error)),
                    };
                let fingerprint = fingerprint(&view.messages[start_idx..=end_idx]);
                match &pending_range.fingerprint {
                    Some(previous) if previous != &fingerprint => {
                        return Ok(partial_or_error(
                            &committed,
                            rejected(
                                "invalid_range",
                                "the target messages changed; regenerate the summary before retrying",
                            ),
                        ));
                    }
                    Some(_) => {}
                    None => pending_range.fingerprint = Some(fingerprint.clone()),
                }
                planned.push(PlannedRange {
                    spec: pending_range.spec.clone(),
                    range: MessageRange {
                        start: view.messages[start_idx].head().id.clone(),
                        end: view.messages[end_idx].head().id.clone(),
                    },
                    start_idx,
                    end_idx,
                    fingerprint,
                    summary_id: None,
                    summary_message: None,
                });
            }
            planned.sort_by(|left, right| right.start_idx.cmp(&left.start_idx));
            for pair in planned.windows(2) {
                if pair[0].start_idx <= pair[1].end_idx {
                    return Ok(partial_or_error(
                        &committed,
                        rejected("invalid_range", "ranges must not overlap"),
                    ));
                }
            }
            for range in planned.iter_mut() {
                let mut replacement = vec![compressed_message(
                    &range.spec.start_id,
                    &range.spec.end_id,
                    &range.spec.summary,
                )];
                if let (Some(meter), Some(model)) = (meter.as_ref(), model.as_ref()) {
                    let input = ReplacementInput {
                        session_id,
                        old_messages: &view.messages,
                        range: (range.start_idx, range.end_idx),
                        summary_output_tokens: None,
                        model,
                        tools: &tools,
                        static_usage,
                    };
                    let _ = apply_replacement_accounting(&input, meter, &mut replacement);
                }
                range.summary_message = replacement.pop();
            }
            let mut revision = view.revision.clone();
            let mut failure: Option<(usize, ReplaceMessageError)> = None;
            for (index, range) in planned.iter_mut().enumerate() {
                match self.replace_one(session_id, &revision, range).await {
                    Ok(next) => {
                        revision = next;
                        committed.push(CommittedRange::from_planned(range));
                    }
                    Err(error) => {
                        failure = Some((index, error));
                        break;
                    }
                }
            }
            let Some((index, error)) = failure else {
                return Ok(succeeded(&input, &committed));
            };
            last_failure = Some(rejected("write_failed", format!("{error:?}")));
            if !stale(&error) || attempt == COMMIT_RETRIES {
                return Ok(partial_or_error(&committed, last_failure.unwrap()));
            }
            // 只重试未提交的区间，并保留首次规划的内容指纹。
            pending = planned[index..]
                .iter()
                .map(|range| PendingRange {
                    spec: range.spec.clone(),
                    fingerprint: Some(range.fingerprint.clone()),
                })
                .collect();
            tokio::time::sleep(COMMIT_RETRY_DELAY).await;
        }
        Ok(partial_or_error(
            &committed,
            last_failure.unwrap_or_else(|| {
                rejected(
                    "write_failed",
                    "the session changed too often while committing the replacement",
                )
            }),
        ))
    }

    /// 读取会话消息视图。
    async fn session_messages(
        &self,
        session_id: &SessionId,
    ) -> Result<context_management_contracts::session::MessageView, ToolRuntimeError> {
        let session = self
            .run
            .get::<SessionService>()
            .map_err(|_| ToolRuntimeError::Unavailable)?;
        let sid = session_id.clone();
        session
            .call_async(move |service, _| {
                let sid = sid.clone();
                async move { service.api.get_session_messages(&sid, None) }
            })
            .await
            .map_err(|error| ToolRuntimeError::Execution {
                detail: format!("{error:?}"),
            })?
            .map_err(|error| ToolRuntimeError::Execution {
                detail: format!("{error:?}"),
            })
    }

    /// 会话创建 / 恢复（含回退）后按当前消息顺序补齐 `msg-N` 映射。
    pub(crate) async fn rebuild_session(&self, session_id: &SessionId) {
        if let Ok(service) = self
            .run
            .service_snapshot::<context_management_contracts::session::service::SessionViewLogService>()
        {
            match service.api.view_log(session_id).await {
                Ok(view) => {
                    let outcome = self.state.rebuild_with(session_id, |push| {
                        view.for_each_slot(&mut |_, slot| {
                            if labelable_slot(slot) {
                                push(slot.message_id_hash);
                            }
                            true
                        })
                    });
                    match outcome {
                        Ok(()) => return,
                        Err(_) => {
                            agent_telemetry::event!(
                                Warn,
                                "compact_range_view_log_slot_failed",
                                session_id = &session_id,
                            );
                            tracing::warn!(
                                target: LOG_TARGET,
                                session_id = %session_id,
                                "error.type" = "view_slot",
                                "compact_range_view_log_slot_failed"
                            );
                        }
                    }
                }
                Err(_) => {
                    agent_telemetry::event!(
                        Warn,
                        "compact_range_view_log_rebuild_failed",
                        session_id = &session_id,
                    );
                    tracing::warn!(
                        target: LOG_TARGET,
                        session_id = %session_id,
                        "error.type" = "view_rebuild",
                        "compact_range_view_log_rebuild_failed"
                    );
                }
            }
        }
        match self.session_messages(session_id).await {
            Ok(view) => self.state.rebuild(session_id, &view.messages),
            Err(_) => {
                agent_telemetry::event!(
                    Warn,
                    "compact_range_refs_rebuild_failed",
                    session_id = &session_id,
                );
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    "error.type" = "session_read",
                    "compact_range_refs_rebuild_failed"
                )
            }
        }
    }

    /// 会话关闭后移除引用状态，不在进程里残留。
    pub(crate) fn reset_session(&self, session_id: &SessionId) {
        self.state.remove(session_id);
    }

    /// 会话删除后清除引用状态与关闭墓碑。
    pub(crate) fn forget_session(&self, session_id: &SessionId) {
        self.state.forget(session_id);
    }

    /// 校验单个区间并返回闭区间位置。
    ///
    /// 端点标签先经引用状态解析回消息标识；解析不到时按原始消息标识定位（兼容直接给出 UUID
    /// 的调用方）。
    fn locate_range(
        &self,
        messages: &[Message],
        resolved: &HashMap<String, u64>,
        spec: &RangeSpecInput,
        anchor: usize,
    ) -> Result<(usize, usize), Value> {
        let Some(start) = position_for_label(messages, resolved, &spec.start_id) else {
            return Err(rejected(
                "not_found",
                format!("startId {} is not in the current context", spec.start_id),
            ));
        };
        let Some(end) = position_for_label(messages, resolved, &spec.end_id) else {
            return Err(rejected(
                "not_found",
                format!("endId {} is not in the current context", spec.end_id),
            ));
        };
        if start > end {
            return Err(rejected(
                "invalid_range",
                "startId must not come after endId in the conversation",
            ));
        }
        if end >= anchor {
            return Err(rejected(
                "invalid_range",
                "the ranges must end before the message that issued this call",
            ));
        }
        if let Some(detail) = pairing_gap(&messages[start..=end]) {
            return Err(rejected("invalid_range", detail));
        }
        Ok((start, end))
    }

    /// 写入一个区间：生成摘要消息、用期望修订替换，并返回推进后的修订。
    async fn replace_one(
        &self,
        session_id: &SessionId,
        revision: &MessageRevision,
        range: &mut PlannedRange,
    ) -> Result<MessageRevision, ReplaceMessageError> {
        let session = self.run.get::<SessionService>().map_err(|_| {
            ReplaceMessageError::Write(MessageWriteError::Internal(
                "session service is unavailable".to_owned(),
            ))
        })?;
        // TODO(compact-range): 原 tool_use 里的 summary 仍留在历史中（与替换消息重复）。
        // 设计稿在发送前投影里把参数改写为 `<hide>`；本仓 PostToolUse hook 只支持
        // `updatedToolOutput`（工具输出），不提供改写已落盘 tool_use 参数的入口，
        // 因此这里不做改写，重复内容由模型侧摘要质量兜底。
        let summary = range.summary_message.take().unwrap_or_else(|| {
            compressed_message(
                &range.spec.start_id,
                &range.spec.end_id,
                &range.spec.summary,
            )
        });
        range.summary_id = Some(summary.head().id.clone());
        let sid = session_id.clone();
        let range_value = range.range.clone();
        let messages = vec![summary];
        let expected = revision.clone();
        let receipt: AppendReceipt = session
            .call_async(move |service, _| {
                let sid = sid.clone();
                let range_value = range_value.clone();
                let messages = messages.clone();
                let expected = expected.clone();
                async move {
                    service
                        .api
                        .replace_message(&sid, range_value, messages, Some(expected))
                        .await
                }
            })
            .await
            .map_err(|error| {
                ReplaceMessageError::Write(MessageWriteError::Internal(format!("{error:?}")))
            })??;
        Ok(MessageRevision {
            revision_id: receipt.revision.to_string(),
        })
    }

    /// 会话当前模型的工具定义清单；目录缺席或查询失败按空清单估算。
    async fn tool_schemas(&self, session_id: &SessionId, model: &ModelRef) -> Vec<ToolSchema> {
        let catalog = match self.run.service_snapshot::<ToolCatalogService>() {
            Ok(catalog) => catalog,
            Err(_) => return Vec::new(),
        };
        catalog
            .api
            .list_tools(session_id, None, model)
            .await
            .unwrap_or_default()
    }
}

/// 替换消息：一条合成的 user 消息，正文是固定前缀加摘要。
fn compressed_message(start: &str, end: &str, summary: &str) -> Message {
    let mut body = ConversationMessage::new(vec![MessageBlock::Text {
        text: format!("{COMPRESSED_BLOCK_HEADER}{}", summary.trim()),
    }]);
    body.synthesized = true;
    body.head = MessageHead {
        id: MessageId(format!("compress-{start}-{end}")),
        uuid: Uuid::new_v4().to_string(),
        timestamp: chrono::Utc::now().to_rfc3339(),
        meta: BTreeMap::from([(COMPRESSED_MESSAGE_META.to_owned(), Value::Bool(true))]),
        ..MessageHead::new()
    };
    Message::User(body)
}

/// 把模型侧标签解析成消息视图里的位置；标签解析失败时按原始消息标识定位。
fn position_for_label(
    messages: &[Message],
    resolved: &HashMap<String, u64>,
    label: &str,
) -> Option<usize> {
    if let Some(&hash) = resolved.get(label) {
        return messages
            .iter()
            .position(|message| hash_message_id(&message.head().id.0) == hash);
    }
    messages
        .iter()
        .position(|message| message.head().id.0 == label)
}

fn labelable_slot(slot: context_management_contracts::session::service::SessionViewSlot) -> bool {
    !slot.empty_message_id && (slot.is_user || (slot.is_assistant && slot.assistant_has_text))
}

fn position(messages: &[Message], label: &str) -> Option<usize> {
    messages
        .iter()
        .position(|message| message.head().id.0 == label)
}

/// 本轮调用消息的位置：优先用调用上下文给出的消息 id，缺失时退回最后一条调用本工具的
/// assistant 消息。
fn call_anchor(messages: &[Message], tool_message_id: Option<&str>) -> Option<usize> {
    if let Some(id) = tool_message_id
        && let Some(index) = position(messages, id)
    {
        return Some(index);
    }
    messages.iter().rposition(|message| {
        message.blocks().iter().any(|block| {
            matches!(block, MessageBlock::ToolUse { name, .. } if name == RANGE_COMPRESS_TOOL_NAME)
        })
    })
}

/// 区间内的 tool_use / tool_result 必须成对：断开的区间会让后面的历史不合法。
fn pairing_gap(messages: &[Message]) -> Option<String> {
    let mut uses = std::collections::HashSet::new();
    let mut results = std::collections::HashSet::new();
    for message in messages {
        for block in message.blocks() {
            match block {
                MessageBlock::ToolUse { id, .. } => {
                    uses.insert(id.as_str().to_owned());
                }
                MessageBlock::ToolResult { tool_use_id, .. } => {
                    results.insert(tool_use_id.as_str().to_owned());
                }
                _ => {}
            }
        }
    }
    (uses != results).then(|| {
        "the range splits a tool_use / tool_result pair; widen it to include both".to_owned()
    })
}

/// 成功回执：每个区间的标签、替换条数与生成的摘要消息标识。
fn succeeded(input: &CompressRangeInput, committed: &[CommittedRange]) -> Value {
    let mut ranges = Vec::with_capacity(committed.len());
    let mut replaced = 0;
    for range in committed {
        replaced += range.replaced;
        ranges.push(json!({
            "startId": range.start_label,
            "endId": range.end_label,
            "replacedMessages": range.replaced,
            "messageId": range.summary_id.as_ref().map(|id| id.0.clone()),
        }));
    }
    let mut value = json!({
        "status": "compressed",
        "ranges": ranges,
        "replacedMessages": replaced,
    });
    if let Some(topic) = &input.topic {
        value["topic"] = json!(topic);
    }
    value
}

/// 失败或部分成功的回执：有已提交区间时返回 `partial` 并列出它们，否则返回原始错误。
fn partial_or_error(committed: &[CommittedRange], failure: Value) -> Value {
    if committed.is_empty() {
        return failure;
    }
    let ranges: Vec<Value> = committed
        .iter()
        .map(|range| {
            json!({
                "startId": range.start_label,
                "endId": range.end_label,
                "replacedMessages": range.replaced,
                "messageId": range.summary_id.as_ref().map(|id| id.0.clone()),
            })
        })
        .collect();
    json!({
        "status": "partial",
        "committed": ranges,
        "failed": failure,
    })
}

/// 区间目标消息的内容快照：重试时用于判断内容是否已经变化。
fn fingerprint(messages: &[Message]) -> Vec<(MessageId, String)> {
    messages
        .iter()
        .map(|message| (message.head().id.clone(), format!("{:?}", message.blocks())))
        .collect()
}

/// 提示修订冲突：提交失败但可重试。
fn stale(error: &ReplaceMessageError) -> bool {
    matches!(
        error,
        ReplaceMessageError::Write(MessageWriteError::StaleRevision { .. })
    )
}

/// 校验失败的工具结果：`status=error` 由结果描述映射为 `is_error`。
fn rejected(code: &str, detail: impl Into<String>) -> Value {
    json!({
        "status": "error",
        "code": code,
        "error": detail.into(),
    })
}

fn produced(value: Value) -> ToolBodyOutput {
    ToolBodyOutput::Produced(ToolRawOutput::new(value))
}

/// 子 agent 判定：身份存在且根节点不是当前节点时，调用方是某个 agent 的后代。
fn is_subagent(identity: Option<&core_contracts::AgentIdentity>) -> bool {
    identity.is_some_and(core_contracts::AgentIdentity::is_descendant)
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/compact_range/compress/tests.rs"]
mod tests;
