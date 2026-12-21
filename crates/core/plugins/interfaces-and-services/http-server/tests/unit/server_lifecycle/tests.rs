use axum::http::StatusCode;

use super::reload_status;

/// No failures is a full success even when every domain had nothing to reload.
#[test]
fn reload_without_failures_is_ok() {
    assert_eq!(reload_status(0, 0), StatusCode::OK);
    assert_eq!(reload_status(3, 0), StatusCode::OK);
}

/// A mix of successes and failures is reported as multi-status.
#[test]
fn partial_reload_is_multi_status() {
    assert_eq!(reload_status(2, 1), StatusCode::MULTI_STATUS);
}

/// Only an all-failed reload is an error.
#[test]
fn failed_reload_is_an_error() {
    assert_eq!(reload_status(0, 2), StatusCode::INTERNAL_SERVER_ERROR);
}

#[tokio::test]
async fn reload_keeps_per_domain_results_on_partial_and_total_failure() {
    for status in [StatusCode::MULTI_STATUS, StatusCode::INTERNAL_SERVER_ERROR] {
        let result = super::ReloadResult {
            results: [(
                "plugins".to_owned(),
                super::ReloadResultResultsValue {
                    success: 0,
                    failed: 1,
                    errors: vec!["failed".to_owned()],
                },
            )]
            .into(),
        };
        let response = super::reload_response(status, result);
        assert_eq!(response.status(), status);
        let bytes = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let data = if status.is_server_error() {
            assert_eq!(body["error"]["error_code"], "server.reload_failed");
            &body["error"]["details"]
        } else {
            &body
        };
        assert_eq!(data["results"]["plugins"]["errors"][0], "failed");
    }
}
