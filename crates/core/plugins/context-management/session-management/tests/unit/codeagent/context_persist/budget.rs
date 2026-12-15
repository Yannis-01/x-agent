//! `context-persist` 每消息预算的单元测试：预算上限钳制、消息分组、三分区、预算计划与统计。

use context_management_contracts::ToolCallId as ToolUseId;

use super::*;
use crate::codeagent::context_persist::ContentReplacementState;
use crate::codeagent::context_persist::utf16_len;

fn id(value: &str) -> ToolUseId {
    ToolUseId::new(value.to_owned())
}

fn candidate(tool_use_id: &str, tool_name: &str, size: usize) -> BudgetCandidate {
    BudgetCandidate {
        tool_use_id: id(tool_use_id),
        tool_name: tool_name.to_owned(),
        content: "x".repeat(size),
    }
}

fn user(message_id: &str, candidates: Vec<BudgetCandidate>) -> BudgetMessage {
    BudgetMessage {
        message_id: message_id.to_owned(),
        role: MessageRole::User,
        candidates,
    }
}

fn assistant(message_id: &str, candidates: Vec<BudgetCandidate>) -> BudgetMessage {
    BudgetMessage {
        message_id: message_id.to_owned(),
        role: MessageRole::Assistant,
        candidates,
    }
}

#[test]
fn budget_limit_falls_back_without_model() {
    assert_eq!(
        get_per_message_budget_limit(None),
        MAX_TOOL_RESULTS_PER_MESSAGE_CHARS
    );
}

#[test]
fn budget_limit_uses_half_of_available_window() {
    let limit = get_per_message_budget_limit(Some(ModelWindow {
        context_window: 200_000,
        max_output_tokens: 8_000,
    }));
    assert_eq!(limit, 96_000);
}

#[test]
fn budget_limit_clamps_to_design_bounds() {
    let wide = get_per_message_budget_limit(Some(ModelWindow {
        context_window: 400_000,
        max_output_tokens: 8_000,
    }));
    assert_eq!(wide, MAX_PER_MESSAGE_BUDGET_CHARS);
    let narrow = get_per_message_budget_limit(Some(ModelWindow {
        context_window: 100_000,
        max_output_tokens: 8_000,
    }));
    assert_eq!(narrow, MIN_PER_MESSAGE_BUDGET_CHARS);
    let negative = get_per_message_budget_limit(Some(ModelWindow {
        context_window: 1_000,
        max_output_tokens: 8_000,
    }));
    assert_eq!(negative, MIN_PER_MESSAGE_BUDGET_CHARS);
}

#[test]
fn consecutive_user_messages_are_merged_and_assistant_ids_deduplicated() {
    let messages = vec![
        user("u1", vec![candidate("t1", "Bash", 10_usize)]),
        user("u2", vec![candidate("t2", "Bash", 20_usize)]),
        assistant("a1", vec![]),
        assistant("a1", vec![]),
        user("u3", vec![candidate("t3", "Read", 30_usize)]),
        assistant("a2", vec![]),
    ];
    let groups = collect_candidates_by_message(&messages);
    assert_eq!(groups.len(), 4_usize);
    assert_eq!(groups[0].message_ids, vec!["u1", "u2"]);
    assert_eq!(groups[0].candidates.len(), 2_usize);
    assert_eq!(groups[1].message_ids, vec!["a1"]);
    assert_eq!(groups[2].message_ids, vec!["u3"]);
    assert_eq!(groups[3].message_ids, vec!["a2"]);
}

#[test]
fn partition_splits_must_reapply_frozen_and_fresh() {
    let mut state = ContentReplacementState::new("session-1");
    state.record_replacement(id("t1"), "<persisted-output>one".to_owned());
    state.freeze(id("t2"));
    let group = MessageGroup {
        message_ids: vec!["u1".to_owned()],
        candidates: vec![
            candidate("t1", "Bash", 100_usize),
            candidate("t2", "Read", 200_usize),
            candidate("t3", "Grep", 50_usize),
            candidate("t4", "Grep", 300_usize),
        ],
    };
    let partition = partition_group(&group, &state);
    assert_eq!(partition.must_reapply.len(), 1_usize);
    assert_eq!(partition.must_reapply[0].0, id("t1"));
    assert_eq!(partition.frozen, vec![id("t2")]);
    // fresh 按 size 降序。
    assert_eq!(partition.fresh[0].tool_use_id, id("t4"));
    assert_eq!(partition.fresh[1].tool_use_id, id("t3"));
}

#[test]
fn partition_excludes_already_compacted_content() {
    let state = ContentReplacementState::new("session-1");
    let group = MessageGroup {
        message_ids: vec!["u1".to_owned()],
        candidates: vec![BudgetCandidate {
            tool_use_id: id("t1"),
            tool_name: "Bash".to_owned(),
            content: "<persisted-output>\nalready compacted".to_owned(),
        }],
    };
    let partition = partition_group(&group, &state);
    assert!(partition.fresh.is_empty());
    assert!(partition.frozen.is_empty());
    assert_eq!(partition.already_compacted, 1_usize);
}

#[test]
fn plan_persists_largest_fresh_until_under_budget() {
    let state = ContentReplacementState::new("session-1");
    let group = MessageGroup {
        message_ids: vec!["u1".to_owned()],
        candidates: vec![
            candidate("t1", "Bash", 60_usize),
            candidate("t2", "Bash", 50_usize),
            candidate("t3", "Bash", 30_usize),
        ],
    };
    let plan = plan_message_budget(std::slice::from_ref(&group), &state, 70_usize);
    assert_eq!(plan.messages_over_budget, 1_usize);
    assert_eq!(plan.groups[0].total_chars, 140_usize);
    // 140 → 落盘 60 后 80 仍超，再落盘 50 → 30 回到上限内。
    let picked: Vec<&ToolUseId> = plan
        .to_persist
        .iter()
        .map(|(_, candidate)| &candidate.tool_use_id)
        .collect();
    assert_eq!(picked, vec![&id("t1"), &id("t2")]);
}

#[test]
fn plan_keeps_group_untouched_when_within_budget() {
    let state = ContentReplacementState::new("session-1");
    let group = MessageGroup {
        message_ids: vec!["u1".to_owned()],
        candidates: vec![candidate("t1", "Bash", 10_usize)],
    };
    let plan = plan_message_budget(std::slice::from_ref(&group), &state, 100_usize);
    assert_eq!(plan.messages_over_budget, 0_usize);
    assert!(plan.to_persist.is_empty());
}

#[test]
fn summarize_reports_sizes_counts_and_replays() {
    let mut state = ContentReplacementState::new("session-1");
    state.record_replacement(id("t1"), "<persisted-output>one".to_owned());
    state.freeze(id("t2"));
    let groups = vec![MessageGroup {
        message_ids: vec!["u1".to_owned()],
        candidates: vec![
            candidate("t1", "Bash", 40_usize),
            candidate("t2", "Read", 10_usize),
            candidate("t3", "Grep", 20_usize),
            BudgetCandidate {
                tool_use_id: id("t4"),
                tool_name: "Grep".to_owned(),
                content: "<persisted-output>\ncompacted".to_owned(),
            },
        ],
    }];
    let plan = plan_message_budget(&groups, &state, 1_000_usize);
    let stats = summarize_plan(&groups, &plan);
    assert_eq!(stats.per_message_limit, 1_000_usize);
    assert_eq!(stats.fresh_size, 20_usize);
    assert_eq!(stats.frozen_size, 10_usize);
    assert_eq!(stats.reapplied_count, 1_usize);
    assert_eq!(stats.tool_counts.get("Grep"), Some(&2_usize));
    assert_eq!(stats.skip_reasons, vec!["already_compacted"]);
    assert_eq!(
        stats.chars_before,
        70_usize + utf16_len("<persisted-output>\ncompacted")
    );
    assert_eq!(stats.chars_after, stats.chars_before);
}

#[test]
fn assistant_message_with_candidates_forms_its_own_group() {
    let messages = vec![assistant("a1", vec![candidate("t1", "Bash", 5_usize)])];
    let groups = collect_candidates_by_message(&messages);
    assert_eq!(groups.len(), 1_usize);
    assert_eq!(groups[0].candidates.len(), 1_usize);
}
