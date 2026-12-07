use super::*;
use agent_runtime_contracts::execution_and_scheduling::{ToolResult, ToolResultData};

/// 一个已经确定结果的准备项，不含待执行的调用。
fn settled(text: &str) -> PreparedSlot<String> {
    PreparedSlot::Settled(ToolResult::Completed(ToolResultData::from(text.to_owned())))
}

/// 一个可以执行的准备项，带给定的执行方式。
fn runnable(effect: CallEffect) -> PreparedSlot<String> {
    PreparedSlot::Runnable {
        effect,
        call: "ignored".to_owned(),
    }
}

#[test]
fn ut_empty_batch_is_parallel() {
    let batch: Vec<PreparedSlot<String>> = Vec::new();
    assert_eq!(batch_mode(&batch), BatchMode::Parallel);
}

#[test]
fn ut_all_parallel_calls_run_in_parallel() {
    let batch = vec![
        runnable(CallEffect::Parallel),
        runnable(CallEffect::Parallel),
        runnable(CallEffect::Parallel),
    ];
    assert_eq!(batch_mode(&batch), BatchMode::Parallel);
}

#[test]
fn ut_any_exclusive_call_makes_the_batch_sequential() {
    let batch = vec![
        runnable(CallEffect::Parallel),
        runnable(CallEffect::Exclusive),
        runnable(CallEffect::Parallel),
    ];
    assert_eq!(batch_mode(&batch), BatchMode::Sequential);
}

#[test]
fn ut_settled_calls_do_not_affect_the_mode() {
    let batch = vec![settled("done"), runnable(CallEffect::Parallel)];
    assert_eq!(batch_mode(&batch), BatchMode::Parallel);
}

#[test]
fn ut_a_failed_mode_query_is_treated_as_exclusive() {
    let batch = vec![
        runnable(CallEffect::Parallel),
        runnable(CallEffect::Unknown),
    ];
    assert_eq!(batch_mode(&batch), BatchMode::Sequential);
}

#[test]
fn ut_results_are_ordered_by_slot() {
    let mut slots = ResultSlots::new(3);
    slots.put(2, "third".to_owned());
    slots.put(0, "first".to_owned());
    slots.put(1, "second".to_owned());
    assert_eq!(
        slots.collect_in_call_order(),
        Some(vec![
            "first".to_owned(),
            "second".to_owned(),
            "third".to_owned()
        ])
    );
}

#[test]
fn ut_missing_results_cannot_be_collected() {
    let mut slots = ResultSlots::new(3);
    slots.put(0, "first".to_owned());
    slots.put(2, "third".to_owned());
    assert_eq!(slots.collect_in_call_order(), None);
}
