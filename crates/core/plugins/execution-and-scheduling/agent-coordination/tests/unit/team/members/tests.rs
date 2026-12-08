//! `MemberLedger` 的私有记账：按 `(团队, 成员)` 计数、归零删键、守卫只递减一次与关闭错误的
//! 固定文案。
//!
//! 这些用例不需要上游服务，因此用 `super::*` 直接测私有辅助；入口见 `src/team/members.rs` 里的
//! `#[cfg(test)] #[path]`。端到端行为（后台轮次、结算、取消、关闭）在 `tests/team_members.rs`。

use super::*;

/// 一个键：团队名与成员名取固定值之外的名字。
fn key(team_name: &str, member_name: &str) -> RoundKey {
    RoundKey::new(team_name, member_name)
}

#[test]
fn a_fresh_counter_reports_no_rounds() {
    let counts = RoundCounts::default();

    assert_eq!(counts.count(&key("team", "explorer")), 0);
    assert!(
        counts.by_member.lock().unwrap().is_empty(),
        "a fresh counter keeps no entries at all"
    );
}

#[test]
fn counts_are_kept_per_team_and_member() {
    let counts = RoundCounts::default();
    counts.increase(&key("team", "explorer"));
    counts.increase(&key("team", "explorer"));
    counts.increase(&key("team", "reviewer"));

    assert_eq!(counts.count(&key("team", "explorer")), 2);
    assert_eq!(counts.count(&key("team", "reviewer")), 1);
    assert_eq!(
        counts.count(&key("other", "explorer")),
        0,
        "the same member name in another team is another key"
    );
}

#[test]
fn a_key_disappears_when_its_last_round_ends() {
    let counts = RoundCounts::default();
    let explorer = key("team", "explorer");
    counts.increase(&explorer);
    counts.increase(&explorer);

    counts.decrease(&explorer);
    assert_eq!(counts.count(&explorer), 1);

    counts.decrease(&explorer);
    assert_eq!(counts.count(&explorer), 0);
    assert!(
        counts.by_member.lock().unwrap().is_empty(),
        "a zero count is removed instead of kept as an entry"
    );
}

#[test]
fn a_decrease_without_a_count_does_not_go_negative() {
    let counts = RoundCounts::default();

    counts.decrease(&key("team", "explorer"));

    // 饱和减：多减一次不会回绕成一个巨大的活跃轮次数。
    assert_eq!(counts.count(&key("team", "explorer")), 0);
    assert!(counts.by_member.lock().unwrap().is_empty());
}

#[test]
fn the_round_guard_decrements_exactly_once_when_dropped() {
    let counts = Arc::new(RoundCounts::default());
    let tokens = Arc::new(RoundTokens::default());
    let explorer = key("team", "explorer");
    counts.increase(&explorer);
    counts.increase(&explorer);
    let (token_id, _) = tokens.register(&explorer);

    let guard = RoundGuard::new(
        Arc::clone(&counts),
        Arc::clone(&tokens),
        explorer.clone(),
        token_id,
    );
    assert_eq!(
        counts.count(&explorer),
        2,
        "constructing a guard does not count a round"
    );

    drop(guard);

    assert_eq!(
        counts.count(&explorer),
        1,
        "dropping the guard ends one round"
    );
    assert_eq!(
        tokens.cancel_member(&explorer),
        0,
        "dropping the guard also removes that round's cancellation token"
    );
}

#[test]
fn a_member_token_is_removed_one_round_at_a_time() {
    let tokens = RoundTokens::default();
    let explorer = key("team", "explorer");
    let (first, _) = tokens.register(&explorer);
    let (second, _) = tokens.register(&explorer);

    tokens.remove(&explorer, first);

    assert_eq!(
        tokens.cancel_member(&explorer),
        1,
        "only the round whose token was removed is gone"
    );
    tokens.remove(&explorer, second);
    assert_eq!(
        tokens.cancel_member(&explorer),
        0,
        "a token whose round ended is never counted as cancelled"
    );
}

#[test]
fn cancelling_a_member_counts_only_newly_cancelled_tokens() {
    let tokens = RoundTokens::default();
    let explorer = key("team", "explorer");
    let (_, token) = tokens.register(&explorer);

    assert_eq!(tokens.cancel_member(&explorer), 1);
    assert!(token.is_cancelled(), "the round token is cancelled");
    assert_eq!(
        tokens.cancel_member(&explorer),
        0,
        "the same token is not counted twice"
    );
}

#[test]
fn a_member_without_rounds_is_not_confused_with_another_member() {
    let counts = RoundCounts::default();
    counts.increase(&key("team", "reviewer"));

    assert_eq!(counts.count(&key("team", "explorer")), 0);
}

#[test]
fn the_closed_error_is_a_stable_internal_failure() {
    let error = closed();

    assert!(
        matches!(error, AgentCoordinationError::Internal { ref detail }
            if detail == "the member ledger is closed"),
        "the closed ledger reports a fixed sentence: {error:?}"
    );
    assert_eq!(
        error.code(),
        "internal",
        "the code is what callers match on, not the sentence"
    );
}
