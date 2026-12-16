//! 每消息预算：上限计算、消息分组、三分区与预算计划（全部为纯函数）。
//!
//! 设计稿 `sr.tool-persist.enforce-message-budget`：一轮内多个工具结果总字符超出按模型窗口
//! 计算的预算上限时，选**最大的 FRESH**（已见未替换）内容落盘为预览，FROZEN（已替换过）与
//! mustReapply（已有替换记录）保留原样。本路径**从不**把内容清除为占位符。
//!
//! # 阈值口径
//!
//! - 有模型窗口时：`max(75_000, min(125_000, 0.5 × (contextWindow − maxOutputTokens)))`；
//! - 没有模型窗口时退回 `MAX_TOOL_RESULTS_PER_MESSAGE_CHARS = 200_000`。
//!
//! # 无需动作
//!
//! NOTE(context-persist-budget)：每消息预算的上限与消息分组是纯函数，执行时机由 `turn` 模块在
//! 轮末扫描会话视图时驱动（消息组直接从 `MessageView` 派生），本模块不需要自己的事件订阅或调度
//! 入口，因此无需动作。若将来轮末扫描改为由事件载荷驱动、或预算口径不再能从 `MessageView`
//! 派生，回看此处重新评估是否要引入事件接线。

use std::collections::{BTreeMap, HashSet};

use context_management_contracts::ToolCallId as ToolUseId;

use super::preview::utf16_len;
use super::state::ContentReplacementState;

/// 工具结果字符数的协议缺省上限（`DEFAULT_MAX_RESULT_SIZE_CHARS`）。
pub const DEFAULT_MAX_RESULT_SIZE_CHARS: usize = 50_000_usize;

/// 每消息预算下限（`1.5 × 50_000`）。
pub const MIN_PER_MESSAGE_BUDGET_CHARS: usize = 75_000_usize;

/// 每消息预算上限（`2.5 × 50_000`）。
pub const MAX_PER_MESSAGE_BUDGET_CHARS: usize = 125_000_usize;

/// 没有模型窗口时的每消息回退上限。
pub const MAX_TOOL_RESULTS_PER_MESSAGE_CHARS: usize = 200_000_usize;

/// 计算预算上限所需的模型窗口信息。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ModelWindow {
    /// 上下文窗口（token）。
    pub context_window: usize,
    /// 最大输出 token。
    pub max_output_tokens: usize,
}

/// 每消息预算上限。
pub fn get_per_message_budget_limit(model: Option<ModelWindow>) -> usize {
    match model {
        None => MAX_TOOL_RESULTS_PER_MESSAGE_CHARS,
        Some(window) => {
            let available = window
                .context_window
                .saturating_sub(window.max_output_tokens);
            let half = available / 2_usize;
            half.clamp(MIN_PER_MESSAGE_BUDGET_CHARS, MAX_PER_MESSAGE_BUDGET_CHARS)
        }
    }
}

/// 消息角色（只区分影响分组的 user / assistant）。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MessageRole {
    /// 用户消息（工具结果块所在的角色）。
    User,
    /// 助手消息（工具调用块所在的角色）。
    Assistant,
}

/// 待预算的一条工具结果候选。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BudgetCandidate {
    /// 工具调用 ID。
    pub tool_use_id: ToolUseId,
    /// 工具名（只用于统计与遥测）。
    pub tool_name: String,
    /// 候选正文（字符数统计与落盘都用它）。
    pub content: String,
}

impl BudgetCandidate {
    /// 候选正文字符数（UTF-16 code units）。
    pub fn size(&self) -> usize {
        utf16_len(&self.content)
    }
}

/// 参与预算的一条消息。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BudgetMessage {
    /// 消息 ID（assistant 去重依据）。
    pub message_id: String,
    /// 消息角色。
    pub role: MessageRole,
    /// 消息里携带的工具结果候选。
    pub candidates: Vec<BudgetCandidate>,
}

/// 预算分组：连续 user 消息合并成一组，每条 assistant 消息自成一组。
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct MessageGroup {
    /// 组成这一组的消息 ID（按出现顺序）。
    pub message_ids: Vec<String>,
    /// 组内全部候选。
    pub candidates: Vec<BudgetCandidate>,
}

/// 按 API 级消息分组收集候选（AR-TP-B04）。
///
/// 连续 user 消息合并成一组；assistant 消息按消息 ID 去重（同一条 assistant 消息只算一次）。
pub fn collect_candidates_by_message(messages: &[BudgetMessage]) -> Vec<MessageGroup> {
    let mut groups: Vec<MessageGroup> = Vec::new();
    let mut run: Option<MessageGroup> = None;
    let mut seen_assistant: HashSet<&str> = HashSet::new();
    for message in messages {
        match message.role {
            MessageRole::User => {
                let group = run.get_or_insert_with(MessageGroup::default);
                group.message_ids.push(message.message_id.clone());
                group.candidates.extend(message.candidates.iter().cloned());
            }
            MessageRole::Assistant => {
                if !seen_assistant.insert(message.message_id.as_str()) {
                    continue;
                }
                if let Some(group) = run.take() {
                    groups.push(group);
                }
                groups.push(MessageGroup {
                    message_ids: vec![message.message_id.clone()],
                    candidates: message.candidates.clone(),
                });
            }
        }
    }
    if let Some(group) = run {
        groups.push(group);
    }
    groups
}

/// 一组的候选三分区：mustReapply → frozen → fresh。
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct GroupPartition {
    /// 已有替换记录，按内存 Map 零 I/O 重放的候选（ID + 替换文本）。
    pub must_reapply: Vec<(ToolUseId, String)>,
    /// 已见但未替换，保留原样。
    pub frozen: Vec<ToolUseId>,
    /// 已见未替换的候选，按字符数降序（预算落盘时的优先次序）。
    pub fresh: Vec<BudgetCandidate>,
    /// 内容已是 `<persisted-output>` 预览块、被排除出候选的数量。
    pub already_compacted: usize,
}

/// 三分区。`fresh` 按 size 降序。
pub fn partition_group(group: &MessageGroup, state: &ContentReplacementState) -> GroupPartition {
    let mut partition = GroupPartition::default();
    for candidate in &group.candidates {
        if ContentReplacementState::is_content_already_compacted(&candidate.content) {
            partition.already_compacted += 1_usize;
            continue;
        }
        let id = &candidate.tool_use_id;
        if let Some(replacement) = state.must_reapply(id) {
            partition
                .must_reapply
                .push((id.clone(), replacement.to_owned()));
            continue;
        }
        if state.is_seen(id) {
            partition.frozen.push(id.clone());
            continue;
        }
        partition.fresh.push(candidate.clone());
    }
    // fresh 按字符数降序；同 size 保持原顺序。
    partition
        .fresh
        .sort_by_key(|candidate| std::cmp::Reverse(candidate.size()));
    partition
}

/// 单组的预算判定。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GroupPlan {
    /// 组在输入里的下标。
    pub group_index: usize,
    /// 三分区结果。
    pub partition: GroupPartition,
    /// 组内候选总字符数。
    pub total_chars: usize,
    /// 是否超过每消息上限。
    pub over_budget: bool,
}

/// 一次批量预算的计划。
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct BudgetPlan {
    /// 每组的判定结果。
    pub groups: Vec<GroupPlan>,
    /// 需要落盘的最大 fresh 候选（组下标 + 候选）。
    pub to_persist: Vec<(usize, BudgetCandidate)>,
    /// 超预算的组数。
    pub messages_over_budget: usize,
    /// 预算上限。
    pub per_message_limit: usize,
}

/// 按预算上限制定落盘计划：超预算的组从最大的 fresh 开始落盘，直到回到上限内。
///
/// frozen / mustReapply 不参与选择（保留原样，接受超额）。
pub fn plan_message_budget(
    groups: &[MessageGroup],
    state: &ContentReplacementState,
    limit: usize,
) -> BudgetPlan {
    let mut plan = BudgetPlan {
        per_message_limit: limit,
        ..BudgetPlan::default()
    };
    for (group_index, group) in groups.iter().enumerate() {
        let partition = partition_group(group, state);
        let total_chars: usize = group.candidates.iter().map(BudgetCandidate::size).sum();
        let over_budget = total_chars > limit;
        if over_budget {
            plan.messages_over_budget += 1_usize;
            let mut remaining = total_chars;
            for candidate in &partition.fresh {
                if remaining <= limit {
                    break;
                }
                remaining = remaining.saturating_sub(candidate.size());
                plan.to_persist.push((group_index, candidate.clone()));
            }
        }
        plan.groups.push(GroupPlan {
            group_index,
            partition,
            total_chars,
            over_budget,
        });
    }
    plan
}

/// 批量预算的汇总统计（`tool_result.budget.enforced` 的字段来源）。
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct BudgetEnforcementStats {
    /// 每消息上限。
    pub per_message_limit: usize,
    /// fresh 候选总字符数。
    pub fresh_size: usize,
    /// frozen 候选总字符数。
    pub frozen_size: usize,
    /// 本次涉及的跳过原因（`already_compacted` 等）。
    pub skip_reasons: Vec<&'static str>,
    /// 按工具名统计的候选数。
    pub tool_counts: BTreeMap<String, usize>,
    /// 处理前总字符数。
    pub chars_before: usize,
    /// 处理后总字符数。
    pub chars_after: usize,
    /// 超预算的组数。
    pub messages_over_budget: usize,
    /// 重放已有替换的候选数。
    pub reapplied_count: usize,
    /// 落盘失败的候选数。
    pub persist_failed_count: usize,
}

/// 汇总计划统计；`chars_after` 由调用方在真正应用替换后覆盖。
pub fn summarize_plan(groups: &[MessageGroup], plan: &BudgetPlan) -> BudgetEnforcementStats {
    let mut stats = BudgetEnforcementStats {
        per_message_limit: plan.per_message_limit,
        messages_over_budget: plan.messages_over_budget,
        ..BudgetEnforcementStats::default()
    };
    for group_plan in &plan.groups {
        let Some(group) = groups.get(group_plan.group_index) else {
            continue;
        };
        let fresh: HashSet<&ToolUseId> = group_plan
            .partition
            .fresh
            .iter()
            .map(|candidate| &candidate.tool_use_id)
            .collect();
        let frozen: HashSet<&ToolUseId> = group_plan.partition.frozen.iter().collect();
        for candidate in &group.candidates {
            let size = candidate.size();
            stats.chars_before += size;
            *stats
                .tool_counts
                .entry(candidate.tool_name.clone())
                .or_insert(0_usize) += 1_usize;
            if fresh.contains(&candidate.tool_use_id) {
                stats.fresh_size += size;
            }
            if frozen.contains(&candidate.tool_use_id) {
                stats.frozen_size += size;
            }
        }
        stats.reapplied_count += group_plan.partition.must_reapply.len();
        if group_plan.partition.already_compacted > 0_usize
            && !stats.skip_reasons.contains(&"already_compacted")
        {
            stats.skip_reasons.push("already_compacted");
        }
    }
    stats.chars_after = stats.chars_before;
    stats
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/context_persist/budget.rs"]
mod tests;
