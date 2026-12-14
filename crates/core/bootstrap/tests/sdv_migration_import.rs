//! PR-8 只读导入集成测试（sdv_）：构造遗留夹具验证规范化、身份链接稳定、
//! 水印增量续读与幂等、冲突检测（重复副作用/审批矛盾/终态冲突）、在途审批
//! 不伪造终态与负向控制。全程只读：不写内核事实、不切流、不驱动执行。

#[path = "support/migration_legacy.rs"]
mod migration_legacy;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use core_bootstrap::host_adapter::{IdentityMap, turn_id_for};
use core_bootstrap::migration::{
    ConflictCategory, EffectLedgerFactSource, ImportCounts, LegacyApprovalState,
    LegacyEffectSource, LegacyEffectState, LegacyFactReader, LegacyMessageRole, LegacySourceKind,
    LegacySources, MigrationCoordinator, MigrationError,
};
use core_contracts::TurnState;
use core_contracts::agent_kernel::{ApprovalResolution, RunId, RunTerminal as KernelTerminal};
use migration_legacy::*;

#[test]
fn sdv_readonly_import_normalizes_fixture() {
    let fixtures = full_fixture();
    let coordinator = fixtures.coordinator();
    let report = coordinator
        .import_session(&session(), &empty_kernel())
        .expect("import");
    assert!(report.read_only);
    assert!(!report.cutover_blocked);
    assert!(report.conflicts.is_empty());
    assert_eq!(report.imported.messages, 3);
    assert_eq!(report.imported.turns, 1);
    assert_eq!(report.imported.checkpoints, 1);
    assert_eq!(report.imported.effects, 1);
    assert_eq!(report.imported.approvals, 1);
    assert_eq!(report.skipped_idempotent, 0);
    assert_eq!(report.confirmed_effects, 1);

    // 规范化：语义序列/身份保留，正文剥离为摘要。
    let reader = LegacyFactReader::new(fixtures.sources());
    let bundle = reader
        .read_bundle(session().as_str(), None)
        .expect("bundle");
    assert_eq!(bundle.messages[0].role, LegacyMessageRole::User);
    assert_eq!(bundle.messages[0].prompt_id.as_deref(), Some("prompt-1"));
    assert_eq!(bundle.messages[1].role, LegacyMessageRole::Assistant);
    assert_eq!(bundle.messages[2].tool_call_id.as_deref(), Some("call-1"));
    assert_eq!(bundle.transcript_head, Some(3));
    assert!(bundle.checkpoints[0].readable);
    assert_eq!(
        bundle.checkpoints[0].approval_id.as_deref(),
        Some("approval-1")
    );
    assert_eq!(
        bundle.checkpoints[0].pending_call_id.as_deref(),
        Some("call-1")
    );
    let sealed = fixtures.turns.checkpoints.lock().expect("lock")[0]
        .sealed_json
        .clone();
    assert_eq!(bundle.checkpoints[0].seal_digest, hex(&sealed));

    // 报告与规范化事实不携带正文/工具参数。
    let text = report_json(&report);
    assert!(!text.contains("hello"));
    assert!(!text.contains("world"));
    assert!(!text.contains("argument-body"));
    let bundle_text = serde_json::to_string(&bundle.messages).expect("serialize");
    assert!(!bundle_text.contains("hello"));
    assert!(!bundle_text.contains("world"));
}

#[test]
fn sdv_identity_links_stable_and_no_fabricated_run() {
    let fixtures = full_fixture();
    let coordinator = fixtures.coordinator();
    let expected_turn = turn_id_for(&session(), "prompt-1").expect("turn");
    let first = coordinator
        .import_session(&session(), &empty_kernel())
        .expect("import");
    assert!(first.links.iter().any(|link| {
        link.legacy_kind == "legacy_turn"
            && link.legacy_id == "turn-legacy-1"
            && link.turn_id.as_ref() == Some(&expected_turn)
    }));
    assert!(
        first.links.iter().any(|link| {
            link.legacy_kind == "v2_run" && link.legacy_id == "v2-run-turn-legacy-1"
        })
    );
    assert!(first.links.iter().any(|link| {
        link.legacy_kind == "v1_checkpoint" && link.legacy_id == "ckpt-turn-legacy-1-2"
    }));
    // 只读导入不接纳内核 Run：不伪造 run_id。
    assert!(
        coordinator
            .identity()
            .run_for_prompt(&session(), "prompt-1")
            .expect("lookup")
            .is_none()
    );
    let links_after_first = coordinator.identity().links().expect("links").len();
    let second = coordinator
        .import_session(&session(), &empty_kernel())
        .expect("reimport");
    assert!(second.links.is_empty());
    assert_eq!(
        coordinator.identity().links().expect("links").len(),
        links_after_first
    );
    // 确定性派生：新协调器对同一来源得到同一内核 Turn。
    let other = fixtures.coordinator();
    let third = other
        .import_session(&session(), &empty_kernel())
        .expect("import");
    assert!(
        third
            .links
            .iter()
            .any(|link| link.turn_id.as_ref() == Some(&expected_turn))
    );
}

#[test]
fn sdv_watermark_incremental_resume() {
    let fixtures = Fixtures::new();
    let session_text = session().as_str().to_owned();
    fixtures.transcript.0.lock().expect("lock").extend([
        message_entry(1, &session_text, "user", "m-1", Some("prompt-1"), "hello"),
        message_entry(2, &session_text, "assistant", "m-2", None, "world"),
    ]);
    let coordinator = fixtures.coordinator();
    let first = coordinator
        .import_session(&session(), &empty_kernel())
        .expect("import");
    assert_eq!(first.imported.messages, 2);
    // 来源追加后增量续读：只导入新修订。
    fixtures.transcript.0.lock().expect("lock").extend([
        message_entry(3, &session_text, "assistant", "m-3", None, "more"),
        message_entry(4, &session_text, "tool", "m-4", None, "result"),
    ]);
    let second = coordinator
        .import_session(&session(), &empty_kernel())
        .expect("resume");
    assert_eq!(second.imported.messages, 2);
    assert_eq!(second.skipped_idempotent, 0);
    let marks = coordinator
        .watermarks_for_session(&session())
        .expect("marks");
    let revisions: Vec<&str> = marks
        .iter()
        .filter(|mark| mark.source_kind == LegacySourceKind::Transcript)
        .map(|mark| mark.position.as_str())
        .collect();
    assert_eq!(revisions, vec!["1", "2", "3", "4"]);
}

#[test]
fn sdv_watermark_idempotent_reread() {
    let fixtures = full_fixture();
    let coordinator = fixtures.coordinator();
    let first = coordinator
        .import_session(&session(), &empty_kernel())
        .expect("import");
    let second = coordinator
        .import_session(&session(), &empty_kernel())
        .expect("reread");
    assert_eq!(second.imported, ImportCounts::default());
    // 转录按水印增量续读：已导入修订不再重读；对象来源（Turn/检查点/副作用/
    // 审批）全量重读并同键同文幂等跳过，共 4 条。
    assert_eq!(second.skipped_idempotent, 4);
    assert!(second.conflicts.is_empty());
    assert!(second.links.is_empty());
    assert_eq!(first.watermarks.len(), second.watermarks.len());
    assert_eq!(first.watermarks, second.watermarks);
}

#[test]
fn sdv_same_key_different_content_conflict() {
    let fixtures = full_fixture();
    let coordinator = fixtures.coordinator();
    let first = coordinator
        .import_session(&session(), &empty_kernel())
        .expect("import");
    // 同一调用身份变更请求摘要：同键异文。
    fixtures.effects.0.lock().expect("lock")[0].request_digest = hex("changed-request");
    let second = coordinator
        .import_session(&session(), &empty_kernel())
        .expect("reread");
    assert!(second.conflicts.iter().any(|conflict| {
        conflict.category == ConflictCategory::SameKeyDifferentContent
            && conflict.legacy_id == "inv-1"
    }));
    assert!(second.cutover_blocked);
    // 原水印保留，不静默覆盖。
    let original = first
        .watermarks
        .iter()
        .find(|mark| mark.source_kind == LegacySourceKind::Effect && mark.position == "inv-1")
        .expect("original mark");
    let current = coordinator
        .watermarks_for_session(&session())
        .expect("marks");
    let preserved = current
        .iter()
        .find(|mark| mark.source_kind == LegacySourceKind::Effect && mark.position == "inv-1")
        .expect("preserved mark");
    assert_eq!(preserved.content_digest, original.content_digest);
}

#[test]
fn sdv_duplicate_side_effect_conflict() {
    let fixtures = full_fixture();
    // 同一幂等键（审批）接纳了两次不同调用。
    fixtures.effects.0.lock().expect("lock").push(effect_record(
        "inv-2",
        "turn-legacy-1",
        "approval-1",
        LegacyEffectState::Confirmed,
        Some("reference-2"),
    ));
    let report = fixtures
        .coordinator()
        .import_session(&session(), &empty_kernel())
        .expect("import");
    assert!(report.conflicts.iter().any(|conflict| {
        conflict.category == ConflictCategory::DuplicateSideEffect
            && conflict.legacy_id == "approval-1"
    }));
    assert!(report.cutover_blocked);
}

#[test]
fn sdv_approval_state_conflict() {
    let fixtures = full_fixture(); // 遗留审批 Approved
    let kernel = kernel_with(vec![approval_resolved_fact(
        "approval-1",
        ApprovalResolution::Denied,
    )]);
    let report = fixtures
        .coordinator()
        .import_session(&session(), &kernel)
        .expect("import");
    assert!(report.conflicts.iter().any(|conflict| {
        conflict.category == ConflictCategory::ApprovalStateConflict
            && conflict.legacy_id == "approval-1"
    }));
    assert!(report.cutover_blocked);
}

#[test]
fn sdv_terminal_conflict() {
    let fixtures = full_fixture(); // 遗留 Turn Completed
    let kernel = kernel_with(vec![terminal_fact(KernelTerminal::Cancelled)]);
    let report = fixtures
        .coordinator()
        .import_session(&session(), &kernel)
        .expect("import");
    assert!(report.conflicts.iter().any(|conflict| {
        conflict.category == ConflictCategory::TerminalConflict
            && conflict.legacy_id == "turn-legacy-1"
    }));
    assert!(report.cutover_blocked);
}

#[test]
fn sdv_pending_approval_needs_manual_resolve() {
    let fixtures = Fixtures::new();
    fixtures.turns.turns.lock().expect("lock").push(turn_record(
        "turn-legacy-1",
        Some("prompt-1"),
        TurnState::WaitingApproval,
        2,
    ));
    fixtures
        .approvals
        .0
        .lock()
        .expect("lock")
        .push(approval_record(
            "approval-1",
            "turn-legacy-1",
            LegacyApprovalState::Pending,
        ));
    let turn = turn_id_for(&session(), "prompt-1").expect("turn");
    let run = RunId::new("run-kernel-1");
    let kernel = kernel_with(vec![
        approval_pending_fact(&turn, &run, "approval-1", "call-1"),
        waiting_fact("approval-1"),
    ]);
    let coordinator = fixtures.coordinator();
    let report = coordinator
        .import_session(&session(), &kernel)
        .expect("import");
    // 在途审批与内核等待事实一致：无冲突，但必须人工/resolve 续接。
    assert!(report.conflicts.is_empty());
    assert_eq!(report.pending_approvals.len(), 1);
    let pending = &report.pending_approvals[0];
    assert!(pending.needs_manual_resolve);
    assert!(pending.kernel_waiting);
    assert_eq!(pending.target_turn_id, Some(turn));
    // 不伪造终态：导入不接纳 Run，不产生审批终态事实。
    assert!(
        coordinator
            .identity()
            .run_for_prompt(&session(), "prompt-1")
            .expect("lookup")
            .is_none()
    );
    let text = report_json(&report);
    assert!(!text.contains("\"approved\""));
    assert!(!text.contains("\"denied\""));
}

#[test]
fn sdv_pending_approval_contradicts_kernel_terminal() {
    let fixtures = Fixtures::new();
    fixtures.turns.turns.lock().expect("lock").push(turn_record(
        "turn-legacy-1",
        Some("prompt-1"),
        TurnState::WaitingApproval,
        2,
    ));
    fixtures
        .approvals
        .0
        .lock()
        .expect("lock")
        .push(approval_record(
            "approval-1",
            "turn-legacy-1",
            LegacyApprovalState::Pending,
        ));
    let turn = turn_id_for(&session(), "prompt-1").expect("turn");
    let run = RunId::new("run-kernel-1");
    let kernel = kernel_with(vec![approval_resolved_fact(
        "approval-1",
        approved_resolution(&turn, &run, "call-1"),
    )]);
    let report = fixtures
        .coordinator()
        .import_session(&session(), &kernel)
        .expect("import");
    // 遗留仍在途而内核已终态：登记矛盾，不静默采信任一侧。
    assert!(report.conflicts.iter().any(|conflict| {
        conflict.category == ConflictCategory::ApprovalStateConflict
            && conflict.legacy_id == "approval-1"
    }));
    assert_eq!(report.pending_approvals.len(), 1);
    assert!(report.pending_approvals[0].needs_manual_resolve);
    assert!(report.cutover_blocked);
}

#[test]
fn sdv_unknown_effect_never_cancelled() {
    let fixtures = Fixtures::new();
    fixtures.turns.turns.lock().expect("lock").push(turn_record(
        "turn-legacy-1",
        Some("prompt-1"),
        TurnState::Running,
        2,
    ));
    fixtures.effects.0.lock().expect("lock").extend([
        effect_record(
            "inv-1",
            "turn-legacy-1",
            "approval-1",
            LegacyEffectState::Unconfirmed,
            None,
        ),
        effect_record(
            "inv-2",
            "turn-legacy-1",
            "approval-2",
            LegacyEffectState::NotPublished,
            None,
        ),
    ]);
    let report = fixtures
        .coordinator()
        .import_session(&session(), &empty_kernel())
        .expect("import");
    // 跨门未知保留为未知，绝不改记 Cancelled；未发布证据单独计数。
    assert_eq!(report.unknown_effects, vec!["inv-1".to_owned()]);
    assert_eq!(report.not_published_effects, 1);
    assert_eq!(report.confirmed_effects, 0);
    assert!(report.conflicts.is_empty());
    assert!(!report.cutover_blocked);
    let text = report_json(&report);
    assert!(!text.contains("Cancelled"));
    assert!(!text.contains("cancelled"));
}

#[test]
fn sdv_unreadable_checkpoint_conflict() {
    let fixtures = full_fixture();
    let session_text = session().as_str().to_owned();
    fixtures.turns.checkpoints.lock().expect("lock")[0] = checkpoint_record(
        "turn-legacy-1",
        &session_text,
        "approval-1",
        2,
        "call-1",
        Seal::Corrupt,
    );
    let report = fixtures
        .coordinator()
        .import_session(&session(), &empty_kernel())
        .expect("import");
    assert!(report.conflicts.iter().any(|conflict| {
        conflict.category == ConflictCategory::EvidenceUnreadable
            && conflict.legacy_id == "ckpt-turn-legacy-1-2"
    }));
    // 其余类别不受影响，仍完成只读导入。
    assert_eq!(report.imported.messages, 3);
    assert_eq!(report.imported.effects, 1);
    assert!(report.cutover_blocked);
}

#[test]
fn sdv_checkpoint_binding_mismatch() {
    let fixtures = full_fixture();
    let session_text = session().as_str().to_owned();
    fixtures.turns.checkpoints.lock().expect("lock")[0] = checkpoint_record(
        "turn-legacy-1",
        &session_text,
        "approval-1",
        2,
        "call-1",
        Seal::VersionMismatch(9),
    );
    let report = fixtures
        .coordinator()
        .import_session(&session(), &empty_kernel())
        .expect("import");
    assert!(report.conflicts.iter().any(|conflict| {
        conflict.category == ConflictCategory::CheckpointBindingConflict
            && conflict.legacy_id == "ckpt-turn-legacy-1-2"
    }));
}

#[test]
fn sdv_negative_empty_and_failing_source() {
    // 空来源：零导入、无冲突、不阻止切流。
    let empty = Fixtures::new();
    let report = empty
        .coordinator()
        .import_session(&session(), &empty_kernel())
        .expect("import");
    assert_eq!(report.imported, ImportCounts::default());
    assert!(report.conflicts.is_empty());
    assert!(!report.cutover_blocked);
    assert!(report.read_only);
    assert!(report.watermarks.is_empty());

    // 来源失败：整体拒绝，不留下部分水印。
    let failing = Fixtures::new();
    let sources = LegacySources {
        transcript: Arc::new(FailingTranscript),
        turns: failing.turns.clone(),
        effects: failing.effects.clone(),
        approvals: failing.approvals.clone(),
    };
    let coordinator =
        MigrationCoordinator::new(Arc::new(IdentityMap::new()), LegacyFactReader::new(sources));
    let result = coordinator.import_session(&session(), &empty_kernel());
    assert!(matches!(result, Err(MigrationError::SourceUnavailable(_))));
    assert!(
        coordinator
            .watermarks_for_session(&session())
            .expect("marks")
            .is_empty()
    );
}

#[test]
fn sdv_confirmed_effect_vs_kernel_outcome() {
    let fixtures = full_fixture(); // 已确认副作用引用摘要 hex("reference-1")
    let turn = turn_id_for(&session(), "prompt-1").expect("turn");
    let run = RunId::new("run-kernel-1");
    // 内核已提交结果与遗留确认结果不一致：重复副作用冲突。
    let kernel_diff = kernel_with(vec![
        approval_pending_fact(&turn, &run, "approval-1", "call-1"),
        outcome_fact("call-1", test_digest("other-result")),
    ]);
    let report = fixtures
        .coordinator()
        .import_session(&session(), &kernel_diff)
        .expect("import");
    assert!(report.conflicts.iter().any(|conflict| {
        conflict.category == ConflictCategory::DuplicateSideEffect && conflict.legacy_id == "inv-1"
    }));
    // 摘要一致：同一语义结果，无冲突。
    let kernel_same = kernel_with(vec![
        approval_pending_fact(&turn, &run, "approval-1", "call-1"),
        outcome_fact("call-1", test_digest("reference-1")),
    ]);
    let consistent = fixtures
        .coordinator()
        .import_session(&session(), &kernel_same)
        .expect("import");
    assert!(consistent.conflicts.is_empty());
}

#[test]
fn sdv_effect_ledger_source_is_read_only() {
    let scans = Arc::new(AtomicUsize::new(0));
    let writes = Arc::new(AtomicUsize::new(0));
    let ledger = Arc::new(FixtureLedger {
        candidates: vec![
            (
                "inv-1".to_owned(),
                "turn-legacy-1".to_owned(),
                session().as_str().to_owned(),
                "approval-1".to_owned(),
            ),
            (
                "inv-other".to_owned(),
                "turn-other".to_owned(),
                "other-session".to_owned(),
                "approval-other".to_owned(),
            ),
        ],
        scans: scans.clone(),
        writes: writes.clone(),
    });
    let source = EffectLedgerFactSource::new(
        ledger,
        agent_runtime_contracts::ExternalInvocationKind::Tool,
        "codeagent.tool.artifact",
        "0.1.0",
    );
    let records = source.read_effects(session().as_str()).expect("read");
    // 只读扫描：按会话过滤，保守按未知导入，不触碰任何写入口。
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].invocation_id, "inv-1");
    assert_eq!(records[0].state, LegacyEffectState::Unconfirmed);
    assert!(records[0].reference_digest.is_none());
    assert_eq!(scans.load(Ordering::SeqCst), 1);
    assert_eq!(writes.load(Ordering::SeqCst), 0);
}
