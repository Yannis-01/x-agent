//! 轮末大结果落盘：扫描会话消息视图，把超阈值的工具结果落盘为会话媒体并把预览写回消息。
//!
//! 触发形态（以仓现状为准）：设计稿的 `tools.tool_result.persist` 事件在本仓没有发布方，而在
//! `PostToolUse` 时刻工具结果消息可能尚未写入会话，因此本组件**以会话消息视图为权威来源**：
//! 订阅 `agent-runtime/loop-lifecycle` 的 `AfterTurnEnd`（工具结果已追加）与 `PostToolUse`
//! （尽力而为的先手），两者都调用同一份幂等扫描。
//!
//! 处理链：扫描视图 → 排除已落盘（`<persisted-output>` 前缀）→ 阈值 `min(声明, 10_000)`（`Read`
//! 声明 Infinity 豁免）→ `SessionMediaApi::to_media`（`plain`/`tool-result`，按内容哈希去重）→
//! 生成预览 → `build_persisted_output` → `SessionApi::replace_message` 把持久化的预览消息写回视图
//! （原文不再进上下文，重放得到同一份预览）。
//!
//! 每消息预算：消息内工具结果总字符超过 `max(75_000, min(125_000, 0.5 × (窗口 − 最大输出)))`
//! （无窗口时回退 `200_000`）时，按结果大小降序补落盘，直到回到预算内；已落盘的结果保留原样。

use std::collections::BTreeMap;

use context_management_contracts::ToolCallId;
use context_management_contracts::context::service::ContextTokenMeterService;
use context_management_contracts::session::{
    Message, MessageBlock, MessageExt, MessageId, MessageRange,
};
use core_contracts::{ModelRef, SessionId};

use super::LOG_TARGET;
use super::PERSISTENCE_THRESHOLD;
use super::budget::{
    MAX_TOOL_RESULTS_PER_MESSAGE_CHARS, ModelWindow, get_per_message_budget_limit,
};
use super::media;
use super::persist::{ContextPersist, PERSISTED_OUTPUT_PREFIX, build_persisted_output};
use super::preview::{generate_preview, utf16_len};

/// 超限恢复时值得落盘的结果至少要有这么长：预览与文件路径约占 2000 个 UTF-16 单位，比它短的
/// 结果落盘后不会让上下文变小。
pub const RECOVERY_MIN_RESULT_UNITS: usize = 4_000_usize;

/// 声明「无大小上限」的工具名集合：结果原文在转录里可恢复，不需要落盘（设计稿的 Infinity 豁免）。
const UNLIMITED_RESULT_TOOLS: &[&str] = &["Read"];

/// 视图里一条可落盘的工具结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolResultCandidate {
    /// 结果所在的助手/工具消息标识。
    pub message_id: MessageId,
    /// 工具调用 ID。
    pub tool_use_id: ToolCallId,
    /// 工具名（结果的来源工具，只用于豁免与来源归因）。
    pub tool_name: String,
    /// 结果文本。
    pub text: String,
}

/// 一次轮末落盘的统计。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TurnPersistSummary {
    /// 落盘并写回预览的结果条数。
    pub persisted: u32,
    /// 因低于阈值、豁免或已落盘而跳过的条数。
    pub skipped: u32,
    /// 落盘或写回失败的条数（原文保留）。
    pub failed: u32,
}

impl ContextPersist {
    /// 扫描会话视图，落盘超阈值的工具结果并把预览写回消息视图。
    ///
    /// 幂等：已经带 `<persisted-output>` 前缀的结果不会重复落盘；失败只记诊断并保留原文。
    ///
    /// # 参数
    /// - `session_id`：目标会话。
    /// - `model`：本次轮次的模型；预算窗口缺省时用 `MAX_TOOL_RESULTS_PER_MESSAGE_CHARS`。
    /// - `meter`：可选的计量服务，用于读取有效上下文窗口。
    ///
    /// # 返回值
    /// 本轮落盘统计。
    pub async fn persist_turn_results(
        &self,
        session_id: &SessionId,
        model: Option<&ModelRef>,
        meter: Option<&ContextTokenMeterService>,
    ) -> TurnPersistSummary {
        let summary = TurnPersistSummary::default();
        let Some(session) = self.session_service() else {
            return summary;
        };
        let view = match session.api.get_session_messages(session_id, None) {
            Ok(view) => view,
            Err(error) => {
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    error = ?error,
                    "context_persist_session_view_unavailable"
                );
                return summary;
            }
        };
        self.ensure_state(session_id.as_str(), &view.messages);
        let limit = self.message_budget_limit(session_id, model, meter).await;
        let groups = group_candidates(&view.messages);
        let mut summary = summary;
        for (index, candidates) in groups {
            let Some(message) = view.messages.get(index) else {
                continue;
            };
            let selected = select_candidates(message, candidates, limit);
            if selected.is_empty() {
                summary.skipped += 1_u32;
                continue;
            }
            match self.persist_message(session_id, message, &selected).await {
                Ok(persisted) => summary.persisted += persisted,
                Err(error) => {
                    summary.failed += 1_u32;
                    tracing::warn!(
                        target: LOG_TARGET,
                        session_id = %session_id,
                        error = ?error,
                        "context_persist_write_back_failed"
                    );
                }
            }
        }
        summary
    }

    /// 超限恢复用的落盘：把尚未落盘的工具结果从旧到新落盘，返回落盘的结果条数。
    ///
    /// # 参数
    /// - `session_id`：目标会话。
    /// - `before`：只处理这条消息之前的结果，用来把当前轮排除在外；`None` 表示直到视图末尾。
    /// - `keep_recent`：最近的这么多条含工具结果的消息保持原样。
    ///
    /// 已落盘的结果和短于 [`RECOVERY_MIN_RESULT_UNITS`] 的结果跳过。单条消息落盘或写回失败只记
    /// 诊断并保留原文，继续处理后面的消息。
    pub async fn persist_for_recovery(
        &self,
        session_id: &SessionId,
        before: Option<&MessageId>,
        keep_recent: usize,
    ) -> u32 {
        let Some(session) = self.session_service() else {
            return 0_u32;
        };
        let view = match session.api.get_session_messages(session_id, None) {
            Ok(view) => view,
            Err(error) => {
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    error = ?error,
                    "context_persist_recovery_view_unavailable"
                );
                return 0_u32;
            }
        };
        self.ensure_state(session_id.as_str(), &view.messages);
        let groups = group_candidates(&view.messages);
        let limit = before.and_then(|id| {
            view.messages
                .iter()
                .position(|message| &message.head().id == id)
        });
        let tool_messages = groups.len();
        let mut persisted = 0_u32;
        for (ordinal, (index, candidates)) in groups.into_iter().enumerate() {
            let beyond_limit = limit.is_some_and(|limit| index >= limit);
            let protected = ordinal + keep_recent >= tool_messages;
            if beyond_limit || protected {
                continue;
            }
            let fresh: Vec<ToolResultCandidate> =
                candidates.into_iter().filter(worth_persisting).collect();
            if fresh.is_empty() {
                continue;
            }
            let Some(message) = view.messages.get(index) else {
                continue;
            };
            match self.persist_message(session_id, message, &fresh).await {
                Ok(count) => persisted += count,
                Err(error) => {
                    tracing::warn!(
                        target: LOG_TARGET,
                        session_id = %session_id,
                        error = ?error,
                        "context_persist_recovery_write_back_failed"
                    );
                }
            }
        }
        persisted
    }

    /// 每消息预算上限：有窗口按钳制公式，否则回退固定字符数。
    async fn message_budget_limit(
        &self,
        session_id: &SessionId,
        model: Option<&ModelRef>,
        meter: Option<&ContextTokenMeterService>,
    ) -> usize {
        let (Some(model), Some(meter)) = (model, meter) else {
            return get_per_message_budget_limit(None);
        };
        match meter
            .api
            .get_effective_context_window_size(session_id, model)
        {
            Ok(limits) => get_per_message_budget_limit(Some(ModelWindow {
                context_window: usize::try_from(limits.context_window).unwrap_or(usize::MAX),
                max_output_tokens: usize::try_from(limits.max_output).unwrap_or(usize::MAX),
            })),
            Err(_) => MAX_TOOL_RESULTS_PER_MESSAGE_CHARS,
        }
    }

    /// 把一条消息里选中的工具结果落盘，并用一条持久化预览消息替换它。
    ///
    /// 同一条消息里的多个结果一次性替换，避免逐条替换互相覆盖。
    async fn persist_message(
        &self,
        session_id: &SessionId,
        message: &Message,
        candidates: &[ToolResultCandidate],
    ) -> Result<u32, context_management_contracts::context::context_persist::PersistToolResultError>
    {
        let Some(media_service) = self.media_service() else {
            tracing::warn!(
                target: LOG_TARGET,
                session_id = %session_id,
                "context_persist_media_service_unavailable"
            );
            return Err(
                context_management_contracts::context::context_persist::PersistToolResultError {
                    failure_stage: "write_file",
                    errno: None,
                    retryable: true,
                },
            );
        };
        let Some(session) = self.session_service() else {
            return Ok(0_u32);
        };
        let mut replacement = message.clone();
        let mut persisted = 0_u32;
        let Some(conversation) = replacement.conversation_mut() else {
            return Ok(0_u32);
        };
        for block in conversation.content.iter_mut() {
            let MessageBlock::ToolResult {
                tool_use_id,
                content,
                ..
            } = block
            else {
                continue;
            };
            let Some(candidate) = candidates
                .iter()
                .find(|candidate| &candidate.tool_use_id == tool_use_id)
            else {
                continue;
            };
            if candidate
                .text
                .trim_start()
                .starts_with(PERSISTED_OUTPUT_PREFIX)
            {
                continue;
            }
            let path =
                media::store_tool_result(media_service, session_id, candidate.text.as_bytes())
                    .await?;
            let display = media::absolute_path(media_service, session_id, path.0.as_str())
                .await
                .map(|path| path.to_string_lossy().into_owned())
                .unwrap_or_else(|_| path.0.as_str().to_owned());
            let preview = generate_preview(&candidate.text);
            let block_text = build_persisted_output(&display, utf16_len(&candidate.text), &preview);
            *content = serde_json::Value::String(block_text);
            persisted += 1_u32;
            self.with_state_mut(session_id.as_str(), |state| {
                state.record_replacement(tool_use_id.clone(), content_text_of(content));
            });
        }
        if persisted == 0_u32 {
            return Ok(0_u32);
        }
        let range = MessageRange {
            start: message.head().id.clone(),
            end: message.head().id.clone(),
        };
        session
            .api
            .replace_message(session_id, range, vec![replacement], None)
            .await
            .map_err(|error| {
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    error = ?error,
                    "context_persist_replace_message_failed"
                );
                context_management_contracts::context::context_persist::PersistToolResultError {
                    failure_stage: "write_file",
                    errno: None,
                    retryable: true,
                }
            })?;
        Ok(persisted)
    }
}

/// 把候选按所在消息分组（键是消息在视图里的下标）。
fn group_candidates(messages: &[Message]) -> BTreeMap<usize, Vec<ToolResultCandidate>> {
    let names = tool_names(messages);
    let mut groups: BTreeMap<usize, Vec<ToolResultCandidate>> = BTreeMap::new();
    for (index, message) in messages.iter().enumerate() {
        for block in message.blocks() {
            let MessageBlock::ToolResult {
                tool_use_id,
                content,
                ..
            } = block
            else {
                continue;
            };
            let Some(text) = content.as_str() else {
                continue;
            };
            let tool_name = names.get(tool_use_id).cloned().unwrap_or_else(String::new);
            groups.entry(index).or_default().push(ToolResultCandidate {
                message_id: message.head().id.clone(),
                tool_use_id: tool_use_id.clone(),
                tool_name,
                text: text.to_owned(),
            });
        }
    }
    groups
}

/// 助手消息里的 `tool_use_id → 工具名`。
fn tool_names(messages: &[Message]) -> BTreeMap<ToolCallId, String> {
    let mut names = BTreeMap::new();
    for message in messages {
        for block in message.blocks() {
            if let MessageBlock::ToolUse { id, name, .. } = block {
                names.insert(id.clone(), name.clone());
            }
        }
    }
    names
}

/// 选出需要落盘的结果：超阈值且未豁免的；消息总量超预算时按大小补选。
fn select_candidates(
    message: &Message,
    candidates: Vec<ToolResultCandidate>,
    limit: usize,
) -> Vec<ToolResultCandidate> {
    let mut selected: Vec<ToolResultCandidate> = candidates
        .iter()
        .filter(|candidate| needs_persist(candidate))
        .cloned()
        .collect();
    // 预算：消息内结果总量仍超上限时，从大到小补选未落盘的结果。
    let mut remaining = tool_result_chars(message);
    let mut fresh: Vec<&ToolResultCandidate> = candidates
        .iter()
        .filter(|candidate| {
            !candidate
                .text
                .trim_start()
                .starts_with(PERSISTED_OUTPUT_PREFIX)
                && !selected
                    .iter()
                    .any(|chosen| chosen.tool_use_id == candidate.tool_use_id)
        })
        .collect();
    fresh.sort_by_key(|candidate| std::cmp::Reverse(utf16_len(&candidate.text)));
    for candidate in fresh {
        if remaining <= limit {
            break;
        }
        remaining = remaining.saturating_sub(utf16_len(&candidate.text));
        selected.push(candidate.clone());
    }
    selected
}

/// 超限恢复时是否值得落盘：尚未落盘，且明显长于落盘后留下的预览。
fn worth_persisting(candidate: &ToolResultCandidate) -> bool {
    !candidate
        .text
        .trim_start()
        .starts_with(PERSISTED_OUTPUT_PREFIX)
        && utf16_len(&candidate.text) > RECOVERY_MIN_RESULT_UNITS
}

/// 单条结果是否超阈值且不属于豁免工具。
fn needs_persist(candidate: &ToolResultCandidate) -> bool {
    if candidate
        .text
        .trim_start()
        .starts_with(PERSISTED_OUTPUT_PREFIX)
    {
        return false;
    }
    if UNLIMITED_RESULT_TOOLS.contains(&candidate.tool_name.as_str()) {
        return false;
    }
    // 视图里没有工具声明值；未声明的工具按默认阈值处理（`Read` 已在上面按工具名豁免）。
    utf16_len(&candidate.text) > PERSISTENCE_THRESHOLD
}

/// 消息内工具结果总字符数。
fn tool_result_chars(message: &Message) -> usize {
    message
        .blocks()
        .iter()
        .filter_map(|block| match block {
            MessageBlock::ToolResult { content, .. } => content.as_str(),
            _ => None,
        })
        .map(utf16_len)
        .sum()
}

/// 块内容的文本副本（记录到替换状态）。
fn content_text_of(content: &serde_json::Value) -> String {
    content.as_str().unwrap_or_default().to_owned()
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/context_persist/turn.rs"]
mod tests;
