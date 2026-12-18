use super::{PendingStops, hook_output_reportable};
use hook_management_contracts::HookDecision;
use hook_management_contracts::{HookBatchResult, HookOutcome, HookResult};

fn batch(stop_loop: bool, reason: Option<&str>) -> HookBatchResult {
    HookBatchResult {
        outcome: HookOutcome::Success,
        stop_loop,
        results: vec![HookResult {
            stop_loop,
            stop_reason: reason.map(str::to_owned),
            succeeded: true,
            ..Default::default()
        }],
        ..Default::default()
    }
}

#[test]
fn stop_loop_is_recorded_with_the_hook_reason() {
    let pending = PendingStops::default();
    pending.record("session-1", &batch(true, Some("stop requested by hook")));

    let stop = pending.take("session-1").expect("pending stop");
    assert_eq!(stop.reason, "stop requested by hook");
    assert!(pending.take("session-1").is_none());
}

#[test]
fn normal_completion_does_not_record_a_stop() {
    let pending = PendingStops::default();
    pending.record("session-1", &batch(false, None));
    assert!(pending.take("session-1").is_none());
}

#[test]
fn stop_without_a_reason_uses_the_compatibility_default() {
    let pending = PendingStops::default();
    pending.record("session-1", &batch(true, None));
    assert_eq!(
        pending.take("session-1").unwrap().reason,
        "Hook requested stop."
    );
}

#[test]
fn clearing_a_session_discards_a_stale_stop() {
    let pending = PendingStops::default();
    pending.record("session-1", &batch(true, Some("stale")));
    pending.clear("session-1");
    assert!(pending.take("session-1").is_none());
}

/// 空批次与静默成功不产生 `session.hook_output`，客户端不会把内部批次结构当作 hook 输出。
#[test]
fn silent_success_is_not_reported_as_hook_output() {
    let mut empty = HookBatchResult::default();
    empty
        .diagnostics
        .push("hook.field_unsupported:method".into());
    assert!(!hook_output_reportable(&empty));

    let mut succeeded = batch(false, None);
    succeeded.generation = 8;
    assert!(!hook_output_reportable(&succeeded));
}

/// 阻断、失败、系统消息和附加上下文都是客户端需要看到的事实。
#[test]
fn blocking_and_informative_batches_are_reported() {
    let mut denied = HookBatchResult::default();
    denied.decision = Some(HookDecision::Deny);
    assert!(hook_output_reportable(&denied));

    let mut blocking = HookBatchResult::default();
    blocking.blocking_errors.push("blocked".into());
    assert!(hook_output_reportable(&blocking));

    let mut failed = HookBatchResult::default();
    failed.outcome = HookOutcome::Failed;
    assert!(hook_output_reportable(&failed));

    let mut context = HookBatchResult::default();
    context.additional_contexts.push("context".into());
    assert!(hook_output_reportable(&context));

    let mut system = HookBatchResult::default();
    system.results.push(HookResult {
        system_message: Some("message".into()),
        ..Default::default()
    });
    assert!(hook_output_reportable(&system));

    let mut result_error = HookBatchResult::default();
    result_error.results.push(HookResult {
        succeeded: false,
        ..Default::default()
    });
    assert!(hook_output_reportable(&result_error));
}
