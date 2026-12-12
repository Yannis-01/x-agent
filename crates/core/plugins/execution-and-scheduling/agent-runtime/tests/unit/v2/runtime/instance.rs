use super::*;
use cordis_plugin_sdk::{CallbackError, CallbackFailure, DispatchError};

/// Cordis 把回调的 panic 转成错误时使用的固定文字。
const PANICKED: &str = "event callback panicked";

fn callback_failures(messages: &[&str]) -> DispatchError {
    DispatchError::Callbacks(
        messages
            .iter()
            .enumerate()
            .map(|(index, message)| CallbackFailure {
                registration: index as u64 + 1,
                error: CallbackError::new(*message),
            })
            .collect(),
    )
}

#[test]
fn a_listener_that_returns_an_error_is_classified_as_failed() {
    let error = callback_failures(&["listener failed"]);

    assert_eq!(continuation_inquiry_error_type(&error), "listener_failed");
}

#[test]
fn a_listener_that_panics_is_classified_as_panicked() {
    let error = callback_failures(&[PANICKED]);

    assert_eq!(continuation_inquiry_error_type(&error), "listener_panicked");
}

#[test]
fn a_panic_among_several_failed_listeners_is_classified_as_panicked() {
    let error = callback_failures(&["listener failed", PANICKED]);

    assert_eq!(
        continuation_inquiry_error_type(&error),
        "listener_panicked",
        "只要有一个监听器 panic，就按 panic 归类"
    );
}

#[test]
fn a_panicking_waterfall_terminal_is_classified_as_panicked() {
    let error = DispatchError::Terminal(CallbackError::new(PANICKED));

    assert_eq!(continuation_inquiry_error_type(&error), "listener_panicked");
}

#[test]
fn a_failing_waterfall_terminal_is_classified_as_failed() {
    let error = DispatchError::Terminal(CallbackError::new("terminal failed"));

    assert_eq!(continuation_inquiry_error_type(&error), "listener_failed");
}

#[test]
fn dispatch_failures_are_classified_by_their_variant() {
    let cases: Vec<(DispatchError, &str)> = vec![
        (DispatchError::InvalidEventName, "invalid_event_name"),
        (DispatchError::ForeignRuntime, "foreign_runtime"),
        (
            DispatchError::EventTypeConflict("agent-runtime/run.continuation"),
            "event_type_conflict",
        ),
        (DispatchError::SequenceExhausted, "sequence_exhausted"),
        (
            DispatchError::WrongMode {
                prepared: cordis_plugin_sdk::DispatchMode::Serial,
                requested: cordis_plugin_sdk::DispatchMode::Parallel,
            },
            "wrong_mode",
        ),
    ];
    for (error, expected) in cases {
        assert_eq!(
            continuation_inquiry_error_type(&error),
            expected,
            "{error:?}"
        );
    }
}

#[test]
fn the_classified_type_never_carries_the_listener_message() {
    let secret = "token=do-not-log-me";
    let error = callback_failures(&[secret]);

    let classified = continuation_inquiry_error_type(&error);

    assert!(!classified.contains(secret));
    assert_eq!(classified, "listener_failed");
}
