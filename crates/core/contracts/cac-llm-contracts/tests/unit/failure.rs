//! 失败视图与结构化调用失败、内核失败之间的往返不丢失失败细节。

use super::*;
use core_contracts::ModelFailureDetail;

/// 契约目前公开、可由归一化错误码认出的失败细节；新增细节时需要同步补充。
const DETAILS: [ModelFailureDetail; 10] = [
    ModelFailureDetail::AuthExpired,
    ModelFailureDetail::ContextWindowExceeded,
    ModelFailureDetail::Network,
    ModelFailureDetail::OutputLimitExceedsWindow,
    ModelFailureDetail::Overloaded,
    ModelFailureDetail::PolicyDenied,
    ModelFailureDetail::Protocol,
    ModelFailureDetail::QuotaExhausted,
    ModelFailureDetail::RequestPayloadTooLarge,
    ModelFailureDetail::Truncated,
];

/// 不对应任何失败细节的归一化错误码，以及没有错误码的情况。
/// `unknown` 既是没有细节的内核失败的公开码，也是细节 `Unknown` 的公开码，按没有细节处理。
const OTHER_CODES: [Option<&str>; 5] = [
    None,
    Some("unknown"),
    Some("rate_limit_exceeded"),
    Some("MODEL_HOOK_INVALID_REQUEST"),
    Some("INVALID_PREPARED_CALL"),
];

fn view_with_code(error_code: Option<&str>) -> ModelFailureView {
    let mut view =
        ModelFailureView::from_call_failure(&CallFailure::from(ErrorCategory::Validation));
    view.error_code = error_code.map(str::to_owned);
    view
}

#[test]
fn call_failure_round_trip_keeps_every_failure_detail() {
    for detail in DETAILS {
        let failure = CallFailure::from(ModelFailure::from_detail(detail));
        let restored = ModelFailureView::from_call_failure(&failure).into_call_failure();
        assert_eq!(
            restored.into_kernel_failure().detail(),
            Some(detail),
            "{detail:?}"
        );
    }
}

#[test]
fn kernel_failure_round_trip_keeps_every_failure_detail() {
    for detail in DETAILS {
        let restored = ModelFailureView::from_kernel_failure(&ModelFailure::from_detail(detail))
            .into_kernel_failure();
        assert_eq!(restored.detail(), Some(detail), "{detail:?}");
    }
}

#[test]
fn round_trip_keeps_the_public_fields() {
    let mut view = view_with_code(Some("context_window_exceeded"));
    view.category = ErrorCategory::ResourceExhausted;
    view.recovery_hint = Some(TerminalRecoveryHint::CompactContext);
    view.upstream_error_code = Some("context_length_exceeded".to_owned());
    view.status_code = Some(413_u16);
    view.headers = vec![("x-request-id".to_owned(), "request".to_owned())];
    view.raw_error = Some("raw".to_owned());

    let failure = view.into_call_failure();

    assert_eq!(failure.category, ErrorCategory::ResourceExhausted);
    assert_eq!(
        failure.error_code.as_deref(),
        Some("context_window_exceeded")
    );
    assert_eq!(
        failure.recovery_hint,
        Some(TerminalRecoveryHint::CompactContext)
    );
    assert_eq!(
        failure.upstream_error_code.as_deref(),
        Some("context_length_exceeded")
    );
    assert_eq!(failure.status_code, Some(413_u16));
    assert_eq!(
        failure.headers,
        vec![("x-request-id".to_owned(), "request".to_owned())]
    );
    assert_eq!(failure.raw_error.as_deref(), Some("raw"));
}

#[test]
fn codes_that_are_not_failure_details_stay_detail_less() {
    for error_code in OTHER_CODES {
        let restored = view_with_code(error_code).into_call_failure();
        assert_eq!(
            restored.into_kernel_failure().detail(),
            None,
            "{error_code:?}"
        );
    }
}
