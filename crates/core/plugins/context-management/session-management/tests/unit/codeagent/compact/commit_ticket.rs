//! 提交票据核对与结果来源判定的单元测试。

use context_management_contracts::session::{CommitTicket, MessageRevision};
use context_management_contracts::session_management::compact::{
    CompactError, CompactResultOrigin, CompactTrigger, CompactionResult,
};

use super::*;

fn revision(id: &str) -> MessageRevision {
    MessageRevision {
        revision_id: id.to_owned(),
    }
}

fn ticket(target: &str) -> CommitTicket {
    CommitTicket {
        operation_id: "op".to_owned(),
        target_revision: revision(target),
    }
}

fn result(commit_ticket: Option<CommitTicket>, origin: CompactResultOrigin) -> CompactionResult {
    CompactionResult {
        boundary_marker: crate::codeagent::compact::boundary_message("op"),
        summary_messages: Vec::new(),
        attachments: Vec::new(),
        hook_results: Vec::new(),
        replace_until: None,
        pre_compact_token_count: 0_u64,
        post_compact_token_count: 0_u64,
        true_post_compact_token_count: 0_u64,
        trigger: CompactTrigger::Manual,
        messages_summarized: 0_u32,
        direction: None,
        raw_summary: "summary".to_owned(),
        commit_ticket,
        origin,
    }
}

/// 没有票据的普通结果不核对修订号：既有重试路径与调用方行为不变。
#[test]
fn result_without_ticket_is_always_accepted() {
    let result = result(None, CompactResultOrigin::Engine);
    assert!(verify_commit_ticket(&result, &revision("9")).is_ok());
}

/// 票据目标修订与当前修订一致时提交。
#[test]
fn matching_ticket_is_accepted() {
    let result = result(Some(ticket("7")), CompactResultOrigin::Engine);
    assert!(verify_commit_ticket(&result, &revision("7")).is_ok());
}

/// 票据目标修订与当前修订不一致时以可诊断错误结束，不静默改用最新修订。
#[test]
fn stale_ticket_reports_commit_ticket_mismatch() {
    let result = result(Some(ticket("7")), CompactResultOrigin::Engine);
    assert_eq!(
        verify_commit_ticket(&result, &revision("8")),
        Err(CompactError::CommitTicketMismatch)
    );
}

/// 预备摘要在事件链中途交付：下游订阅方没有机会撤销。
#[test]
fn prepared_result_leaves_no_downstream_veto() {
    assert!(!downstream_can_revoke(CompactResultOrigin::Prepared));
}

/// 普通压缩结果可能由下游订阅方给出：下游仍有撤销机会。
#[test]
fn engine_result_allows_downstream_veto() {
    assert!(downstream_can_revoke(CompactResultOrigin::Engine));
}
