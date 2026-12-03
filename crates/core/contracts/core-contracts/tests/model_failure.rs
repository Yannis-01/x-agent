use core_contracts::{ErrorCategory, ModelFailure, ModelFailureDetail, ModelUsage};
use serde_json::json;

#[test]
fn projects_sanitized_semantics_and_actual_upstream_status() {
    let failure = ModelFailure::from(ErrorCategory::RateLimited).with_upstream_status(200);
    assert_eq!(failure.public_http_status(), 429);
    assert_eq!(
        serde_json::to_value(failure.to_public_error()).unwrap(),
        json!({"code":"rate_limited","status":200,"message":"请求过于频繁"})
    );
    let failure = ModelFailure::from_detail(ModelFailureDetail::Network)
        .with_usage(Some(ModelUsage::default()));
    assert_eq!(failure.public_http_status(), 502);
    assert_eq!(
        serde_json::to_value(failure.to_public_error()).unwrap(),
        json!({"code":"network","message":"连接模型服务失败"})
    );
}

#[test]
fn distinguishes_context_window_and_request_payload_when_both_use_413() {
    for (detail, code) in [
        (
            ModelFailureDetail::ContextWindowExceeded,
            "context_window_exceeded",
        ),
        (
            ModelFailureDetail::RequestPayloadTooLarge,
            "request_payload_too_large",
        ),
    ] {
        let failure = ModelFailure::from_detail(detail).with_upstream_status(413);
        assert_eq!(failure.category, ErrorCategory::ResourceExhausted);
        assert_eq!(failure.detail(), Some(detail));
        assert_eq!(failure.public_code(), code);
        assert_eq!(failure.upstream_status(), Some(413));
        assert_eq!(failure.public_http_status(), 413);
    }
    let mut failure = ModelFailure::from_detail(ModelFailureDetail::RequestPayloadTooLarge);
    failure.category = ErrorCategory::Validation;
    assert_eq!(failure.public_code(), "validation");
    assert_eq!(failure.public_http_status(), 400);
}
