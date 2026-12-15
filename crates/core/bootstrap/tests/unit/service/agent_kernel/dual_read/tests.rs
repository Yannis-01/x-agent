//! dual_read 单元测试：终态归一、比较器一致性与切流阻断。

use super::*;
use crate::service::agent_kernel::host_adapter::{IdentityLink, operation_id_for, turn_id_for};
use core_contracts::agent_kernel::{DigestAlgorithm, OperationId, RunId};

fn digest_of(label: &str) -> Digest {
    Digest::new(
        DigestAlgorithm::Sha256,
        digest::sha256_hex(label.as_bytes()),
    )
    .expect("fixture digest is canonical")
}

fn session() -> SessionId {
    SessionId::new("session-dual")
}

fn registered_identity() -> (IdentityMap, TurnId, RunId, OperationId) {
    let map = IdentityMap::new();
    let session = session();
    let turn = turn_id_for(&session, "p1").expect("turn");
    let run = RunId::new("run-kernel-1");
    let operation = operation_id_for(&session, "p1").expect("operation");
    map.register_prompt(&session, "p1", "fp-1", &turn, &run, &operation)
        .expect("registration");
    map.register_link(IdentityLink {
        legacy_kind: "v2_run".to_owned(),
        legacy_id: "run-v2-1".to_owned(),
        turn_id: Some(turn.clone()),
        run_id: Some(run.clone()),
        mapping_reason: "dual-read same logical prompt".to_owned(),
    })
    .expect("cross link");
    (map, turn, run, operation)
}

fn legacy_projection() -> LegacyRunProjection {
    LegacyRunProjection {
        session_id: "session-dual".to_owned(),
        submission_id: "sub-1".to_owned(),
        run_id: Some("run-v2-1".to_owned()),
        reply_digest: Some(reply_digest("echo: hello")),
        terminal: TerminalCategory::Completed,
        visibility: VisibilityStatus::Idle,
    }
}

fn kernel_projection(turn: &TurnId, run: &RunId, operation: &OperationId) -> KernelRunProjection {
    KernelRunProjection {
        turn_id: turn.as_str().to_owned(),
        run_id: run.as_str().to_owned(),
        operation_id: operation.as_str().to_owned(),
        binding_digest: digest_of("binding").value,
        reply_digest: Some(reply_digest("echo: hello")),
        terminal: TerminalCategory::Completed,
        visibility: VisibilityStatus::Idle,
    }
}

#[test]
fn terminal_normalization_maps_v2_and_kernel_categories() {
    assert_eq!(
        terminal_from_v2(LoopOutcome::Completed, None),
        TerminalCategory::Completed
    );
    assert_eq!(
        terminal_from_v2(LoopOutcome::Interrupted, None),
        TerminalCategory::Cancelled
    );
    assert_eq!(
        terminal_from_v2(LoopOutcome::Failed, None),
        TerminalCategory::Failed
    );
    for reason in [
        StopReason::MaxTurns,
        StopReason::MaxTokens,
        StopReason::MaxToolCalls,
        StopReason::MaxContinuations,
        StopReason::UnknownUsage,
        StopReason::ContextLimitReached,
    ] {
        assert_eq!(
            terminal_from_v2(LoopOutcome::Stopped, Some(&reason)),
            TerminalCategory::BudgetExceeded
        );
    }
    // 非预算停止没有内核等价终态：保留独立类别，出现即按差异登记。
    assert_eq!(
        terminal_from_v2(
            LoopOutcome::Stopped,
            Some(&StopReason::Requested("ext".to_owned()))
        ),
        TerminalCategory::Stopped
    );
    assert_eq!(
        terminal_from_v2(LoopOutcome::Stopped, None),
        TerminalCategory::Stopped
    );

    assert_eq!(
        terminal_from_kernel(RunTerminal::Completed),
        TerminalCategory::Completed
    );
    assert_eq!(
        terminal_from_kernel(RunTerminal::Cancelled),
        TerminalCategory::Cancelled
    );
    assert_eq!(
        terminal_from_kernel(RunTerminal::Failed),
        TerminalCategory::Failed
    );
    assert_eq!(
        terminal_from_kernel(RunTerminal::BudgetExceeded),
        TerminalCategory::BudgetExceeded
    );
}

#[test]
fn reply_digest_is_stable_and_content_separated() {
    assert_eq!(reply_digest("echo: hello"), reply_digest("echo: hello"));
    assert_ne!(reply_digest("echo: hello"), reply_digest("echo: other"));
    assert_eq!(reply_digest("").len(), 64);
}

#[test]
fn consistent_projections_allow_cutover() {
    let (map, turn, run, operation) = registered_identity();
    let binding_digest = digest_of("binding");
    let report = compare(DualReadInput {
        legacy: &legacy_projection(),
        kernel: &kernel_projection(&turn, &run, &operation),
        identity: &map,
        session_id: &session(),
        prompt_key: "p1",
        expected_binding_digest: &binding_digest,
    })
    .expect("comparison runs");
    assert!(report.consistent);
    assert!(!report.cutover_blocked);
    assert!(report.mismatches.is_empty());
    let categories: Vec<&str> = report
        .checks
        .iter()
        .map(|check| check.category.as_str())
        .collect();
    assert_eq!(
        categories,
        vec![
            "identity.session_turn",
            "identity.prompt_run",
            "identity.cross_run",
            "result.reply",
            "terminal",
            "visibility",
            "binding",
        ]
    );
    assert!(report.checks.iter().all(|check| check.matched));
}

#[test]
fn identity_gaps_block_cutover() {
    let (map, turn, run, operation) = registered_identity();
    let binding_digest = digest_of("binding");
    // 缺少 v2 run↔kernel run 跨链。
    let mut legacy = legacy_projection();
    legacy.run_id = Some("run-v2-unlinked".to_owned());
    let report = compare(DualReadInput {
        legacy: &legacy,
        kernel: &kernel_projection(&turn, &run, &operation),
        identity: &map,
        session_id: &session(),
        prompt_key: "p1",
        expected_binding_digest: &binding_digest,
    })
    .expect("comparison runs");
    assert!(!report.consistent);
    assert!(report.cutover_blocked);
    assert!(
        report
            .mismatches
            .iter()
            .any(|mismatch| mismatch.category == "identity.cross_run")
    );

    // 空登记簿：全部身份类别缺口。
    let empty = IdentityMap::new();
    let report = compare(DualReadInput {
        legacy: &legacy_projection(),
        kernel: &kernel_projection(&turn, &run, &operation),
        identity: &empty,
        session_id: &session(),
        prompt_key: "p1",
        expected_binding_digest: &binding_digest,
    })
    .expect("comparison runs");
    assert!(report.cutover_blocked);
    let identity_gaps: Vec<&str> = report
        .mismatches
        .iter()
        .filter(|mismatch| mismatch.category.starts_with("identity."))
        .map(|mismatch| mismatch.category.as_str())
        .collect();
    assert_eq!(identity_gaps.len(), 3);
}

#[test]
fn result_terminal_visibility_and_binding_divergence_block_cutover() {
    let (map, turn, run, operation) = registered_identity();
    let binding_digest = digest_of("binding");
    let base = kernel_projection(&turn, &run, &operation);

    let mut divergent = base.clone();
    divergent.reply_digest = Some(reply_digest("other reply"));
    let report = compare(DualReadInput {
        legacy: &legacy_projection(),
        kernel: &divergent,
        identity: &map,
        session_id: &session(),
        prompt_key: "p1",
        expected_binding_digest: &binding_digest,
    })
    .expect("comparison runs");
    assert!(report.cutover_blocked);
    assert!(
        report
            .mismatches
            .iter()
            .any(|m| m.category == "result.reply")
    );

    let mut divergent = base.clone();
    divergent.terminal = TerminalCategory::Cancelled;
    let report = compare(DualReadInput {
        legacy: &legacy_projection(),
        kernel: &divergent,
        identity: &map,
        session_id: &session(),
        prompt_key: "p1",
        expected_binding_digest: &binding_digest,
    })
    .expect("comparison runs");
    assert!(report.cutover_blocked);
    assert!(report.mismatches.iter().any(|m| m.category == "terminal"));

    let mut divergent = base.clone();
    divergent.visibility = VisibilityStatus::Busy;
    let report = compare(DualReadInput {
        legacy: &legacy_projection(),
        kernel: &divergent,
        identity: &map,
        session_id: &session(),
        prompt_key: "p1",
        expected_binding_digest: &binding_digest,
    })
    .expect("comparison runs");
    assert!(report.cutover_blocked);
    assert!(report.mismatches.iter().any(|m| m.category == "visibility"));

    let mut divergent = base.clone();
    divergent.binding_digest = digest_of("other-binding").value;
    let report = compare(DualReadInput {
        legacy: &legacy_projection(),
        kernel: &divergent,
        identity: &map,
        session_id: &session(),
        prompt_key: "p1",
        expected_binding_digest: &binding_digest,
    })
    .expect("comparison runs");
    assert!(report.cutover_blocked);
    assert!(report.mismatches.iter().any(|m| m.category == "binding"));
}

#[test]
fn missing_replies_on_both_sides_are_consistent() {
    let (map, turn, run, operation) = registered_identity();
    let binding_digest = digest_of("binding");
    let mut legacy = legacy_projection();
    legacy.reply_digest = None;
    let mut kernel = kernel_projection(&turn, &run, &operation);
    kernel.reply_digest = None;
    let report = compare(DualReadInput {
        legacy: &legacy,
        kernel: &kernel,
        identity: &map,
        session_id: &session(),
        prompt_key: "p1",
        expected_binding_digest: &binding_digest,
    })
    .expect("comparison runs");
    assert!(report.consistent);
    // 单侧缺失回复仍是结果差异。
    kernel.reply_digest = Some(reply_digest("echo: hello"));
    let report = compare(DualReadInput {
        legacy: &legacy,
        kernel: &kernel,
        identity: &map,
        session_id: &session(),
        prompt_key: "p1",
        expected_binding_digest: &binding_digest,
    })
    .expect("comparison runs");
    assert!(report.cutover_blocked);
    assert!(
        report
            .mismatches
            .iter()
            .any(|m| m.category == "result.reply")
    );
}
