//! Request shaping and reply parsing of the Yuanbao provider. No network is
//! touched: the request-side helpers are pure and the reply mapping is tested
//! through the public service error shape.

use crate::TencentCloudSearchProvider;
use crate::provider::{allowed_count, pages_to_sources, parse_pages, request_body};
use serde_json::json;

#[test]
fn the_count_rounds_up_to_a_value_the_service_accepts() {
    assert_eq!(allowed_count(None), 10);
    assert_eq!(allowed_count(Some(1)), 10);
    assert_eq!(allowed_count(Some(10)), 10);
    assert_eq!(allowed_count(Some(11)), 20);
    assert_eq!(allowed_count(Some(50)), 50);
    assert_eq!(
        allowed_count(Some(51)),
        50,
        "the service has no larger count"
    );
}

#[test]
fn the_request_body_carries_the_query_and_the_count() {
    let body: serde_json::Value =
        serde_json::from_slice(&request_body("  rust async  ", 20)).expect("valid JSON");
    assert_eq!(body, serde_json::json!({"Query": "rust async", "Cnt": 20}));
}

#[test]
fn a_provider_without_both_secrets_cannot_be_built() {
    use std::time::Duration;
    let error = TencentCloudSearchProvider::new(crate::ProviderConfig {
        secret_id: "id".into(),
        secret_key: "   ".into(),
        timeout: Duration::from_secs(5),
    })
    .err()
    .expect("a blank secret is rejected");
    assert_eq!(error.code, web_contracts::WebErrorCode::Provider);
}

#[test]
fn every_page_string_is_decoded_before_its_fields_are_read() {
    let reply = json!({
        "Response": {
            "Pages": [
                r#"{"title":"First","url":"https://example.com/a","passage":"Excerpt one","date":"2026-12-01"}"#,
                r#"{"title":"Second","url":"https://example.com/b","passage":"Excerpt two"}"#
            ]
        }
    });
    let pages = parse_pages(&reply).expect("a well-formed envelope");
    assert_eq!(pages.len(), 2);
    let sources = pages_to_sources(pages);
    assert_eq!(sources.len(), 2);
    assert_eq!(sources[0].url, "https://example.com/a");
    assert_eq!(sources[0].title.as_deref(), Some("First"));
    assert_eq!(sources[0].snippet.as_deref(), Some("Excerpt one"));
    assert_eq!(sources[0].published_at.as_deref(), Some("2026-12-01"));
}

#[test]
fn a_service_error_is_reported_and_malformed_pages_are_skipped() {
    let error = parse_pages(
        &json!({"Response": {"Error": {"Code": "AuthFailure", "Message": "rejected"}}}),
    )
    .err()
    .expect("a service error");
    assert_eq!(error.code, web_contracts::WebErrorCode::Provider);
    assert!(error.message.contains("AuthFailure"));

    let pages = parse_pages(
        &json!({"Response": {"Pages": ["not json", r#"{"url":"https://example.com/"}"#]}}),
    )
    .expect("a Pages array is present");
    assert_eq!(pages.len(), 1, "a malformed page string is skipped");
}
