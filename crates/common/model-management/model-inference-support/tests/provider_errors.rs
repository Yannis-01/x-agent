use agent_model_inference_support::{UpstreamError, normalize_http_failure, with_provider_mapper};
use core_contracts::ModelFailureDetail;
use http::StatusCode;
use model_access_contracts::inference::ProviderErrorMapper;
use std::sync::Arc;

struct Rules;
impl ProviderErrorMapper for Rules {
    fn map_error(&self, status: Option<u16>, code: &str) -> Option<ModelFailureDetail> {
        match (status, code) {
            (Some(500), "E100023") | (Some(200), "TOKEN_EXCEEDED") => {
                Some(ModelFailureDetail::ContextWindowExceeded)
            }
            (_, "invalid") => Some(ModelFailureDetail::Network),
            (_, "panicking") => panic!("test mapper"),
            _ => None,
        }
    }
}
#[tokio::test]
async fn concurrent_provider_rules_do_not_leak_or_rewrite_status() {
    let mut tasks = Vec::new();
    for id in 0..9 {
        let rules = (id < 5).then(|| Arc::new(Rules) as Arc<dyn ProviderErrorMapper>);
        tasks.push(tokio::spawn(with_provider_mapper(rules, async move {
            tokio::task::yield_now().await;
            let failure = normalize_http_failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                Some(br#"{"error":{"code":"E100023"}}"#),
            );
            assert_eq!(failure.upstream_status(), Some(500));
            assert_eq!(failure.public_http_status(), if id < 5 { 413 } else { 503 });
            let frame = UpstreamError::from_body(br#"{"error":{"code":"TOKEN_EXCEEDED"}}"#)
                .unwrap()
                .embedded_failure();
            assert_eq!(
                frame.public_code(),
                if id < 5 {
                    "context_window_exceeded"
                } else {
                    "unavailable"
                }
            );
        })));
    }
    for t in tasks {
        t.await.unwrap();
    }
}
#[tokio::test]
async fn permission_errors_and_bad_mappers_are_safe() {
    with_provider_mapper(Some(Arc::new(Rules)), async {
        for code in ["invalid", "panicking", "unknown"] {
            let body = serde_json::to_vec(&serde_json::json!({"error":{"code":code}})).unwrap();
            let f = normalize_http_failure(StatusCode::INTERNAL_SERVER_ERROR, Some(&body));
            assert_eq!(f.public_code(), "unavailable");
        }
        let f = normalize_http_failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            Some(br#"{"error":{"type":"permission_error","code":"E100023"}}"#),
        );
        assert_eq!(f.public_code(), "permission_denied");
        let f = normalize_http_failure(StatusCode::PAYLOAD_TOO_LARGE, None);
        assert_eq!(
            (f.public_http_status(), f.upstream_status()),
            (413, Some(413))
        );
        assert!(f.diagnostics().is_none());
    })
    .await;
}
