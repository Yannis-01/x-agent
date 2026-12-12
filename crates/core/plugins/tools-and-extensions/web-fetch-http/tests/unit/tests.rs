use crate::policy::{
    FetchableKind, classify_content_type, is_same_origin, parse_charset, validate_fetch_url,
};

#[test]
fn validate_rejects_non_http_schemes_and_embedded_credentials() {
    assert!(validate_fetch_url("ftp://example.com/file").is_err());
    assert!(validate_fetch_url("https://user:secret@example.com/").is_err());
    assert!(validate_fetch_url("https://example.com/").is_ok());
}

#[test]
fn classify_maps_html_and_text_types_and_refuses_binaries() {
    assert_eq!(
        classify_content_type(Some("text/html; charset=utf-8")),
        Some(FetchableKind::Html)
    );
    assert_eq!(
        classify_content_type(Some("application/json")),
        Some(FetchableKind::Text)
    );
    assert_eq!(classify_content_type(Some("image/png")), None);
    assert_eq!(classify_content_type(None), None);
}

#[test]
fn charset_parameter_is_extracted_case_insensitively() {
    assert_eq!(
        parse_charset(Some("text/html; charset=\"UTF-8\"")),
        Some("utf-8".into())
    );
    assert_eq!(parse_charset(Some("text/plain")), None);
}

#[test]
fn same_origin_compares_scheme_host_and_port() {
    let a = url::Url::parse("https://example.com/a").unwrap();
    let b = url::Url::parse("https://example.com/b").unwrap();
    let c = url::Url::parse("http://example.com/a").unwrap();
    assert!(is_same_origin(&a, &b));
    assert!(!is_same_origin(&a, &c));
}
