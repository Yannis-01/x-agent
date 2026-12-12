//! Environment resolution of the search endpoint settings.

use crate::plugin::{
    ENV_BODY, ENV_FIELD_PREFIX, ENV_HEADERS, ENV_KEY, ENV_RESULTS_PATH, ENV_TIMEOUT_MS, ENV_TOP_K,
    ENV_URL, WebSearchHttpError, resolve,
};
use serde_json::json;
use std::collections::BTreeMap;

/// A variable source that owns its values, so callers may build names at runtime.
fn source(values: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
    let values: BTreeMap<String, String> = values
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect();
    move |name| values.get(name).cloned()
}

fn configured(values: &[(&str, &str)]) -> crate::WebSearchHttpSettings {
    resolve(source(values))
        .expect("valid settings")
        .expect("an endpoint is configured")
}

#[test]
fn an_absent_or_blank_endpoint_leaves_the_provider_unmounted() {
    assert!(resolve(source(&[])).unwrap().is_none());
    assert!(resolve(source(&[(ENV_URL, "   ")])).unwrap().is_none());
    assert!(
        resolve(source(&[(ENV_URL, "https://search.example/api")]))
            .unwrap()
            .is_some()
    );
}

#[test]
fn the_key_becomes_a_bearer_header() {
    let settings = configured(&[
        (ENV_URL, " https://search.example/api "),
        (ENV_KEY, " secret "),
    ]);
    assert_eq!(settings.url, "https://search.example/api");
    assert_eq!(
        settings.headers,
        vec![("Authorization".to_owned(), "Bearer secret".to_owned())]
    );
}

#[test]
fn an_explicit_authorization_header_wins_over_the_key_regardless_of_case() {
    let settings = configured(&[
        (ENV_URL, "https://search.example/api"),
        (ENV_KEY, "secret"),
        (
            ENV_HEADERS,
            r#"{"authorization":"Basic abc","X-Tenant":"t"}"#,
        ),
    ]);
    assert_eq!(
        settings.headers.len(),
        2,
        "the key must not add a second Authorization"
    );
    let authorization = settings
        .headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("authorization"))
        .map(|(_, value)| value.as_str());
    assert_eq!(authorization, Some("Basic abc"));
    assert!(settings.headers.iter().any(|(name, _)| name == "X-Tenant"));
}

#[test]
fn invalid_optional_values_are_reported_by_variable_name() {
    assert!(matches!(
        resolve(source(&[
            (ENV_URL, "https://s.example"),
            (ENV_HEADERS, "[]")
        ])),
        Err(WebSearchHttpError::BadHeaders { .. })
    ));
    assert!(matches!(
        resolve(source(&[(ENV_URL, "https://s.example"), (ENV_BODY, "[1]")])),
        Err(WebSearchHttpError::BadBody { .. })
    ));
    assert!(matches!(
        resolve(source(&[
            (ENV_URL, "https://s.example"),
            (ENV_TIMEOUT_MS, "0")
        ])),
        Err(WebSearchHttpError::NotPositive { .. })
    ));
}

#[test]
fn the_default_body_is_the_cli_shape_and_both_limit_placeholders_are_substituted() {
    let settings = configured(&[(ENV_URL, "https://search.example/api")]);
    assert_eq!(
        settings.body,
        json!({
            "q": "{{query}}",
            "scope": "webpage",
            "includeSummary": false,
            "size": "{{limit}}",
            "topK": "{{limit_number}}",
            "includeRawContent": true,
            "conciseSnippet": false,
        })
    );
    let provider = crate::HttpSearchProvider::new(crate::HttpSearchConfig {
        url: settings.url,
        headers: settings.headers,
        body: settings.body,
        top_k: settings.top_k,
        results_path: settings.results_path,
        url_fields: settings.url_fields,
        title_fields: settings.title_fields,
        snippet_fields: settings.snippet_fields,
        summary_fields: settings.summary_fields,
        published_fields: settings.published_fields,
        summary_paths: settings.summary_paths,
        timeout: settings.timeout,
    })
    .unwrap();
    let rendered = provider.render_body_for_test("rust async", Some(7));
    assert_eq!(rendered["q"], "rust async");
    assert_eq!(rendered["size"], "7");
    assert_eq!(rendered["topK"], 7, "the CLI sends topK as a number");
    assert_eq!(
        provider.config().results_path,
        None,
        "without a configured path the reply is searched"
    );
}

#[test]
fn the_configured_top_k_bounds_the_per_call_limit() {
    let settings = configured(&[(ENV_URL, "https://search.example/api"), (ENV_TOP_K, "5")]);
    assert_eq!(settings.top_k, 5);
    let provider = crate::HttpSearchProvider::new(crate::HttpSearchConfig {
        url: settings.url,
        headers: settings.headers,
        body: settings.body,
        top_k: settings.top_k,
        results_path: settings.results_path,
        url_fields: settings.url_fields,
        title_fields: settings.title_fields,
        snippet_fields: settings.snippet_fields,
        summary_fields: settings.summary_fields,
        published_fields: settings.published_fields,
        summary_paths: settings.summary_paths,
        timeout: settings.timeout,
    })
    .unwrap();
    let rendered = provider.render_body_for_test("rust", Some(30));
    assert_eq!(rendered["size"], "5");
    assert_eq!(rendered["topK"], 5);
    let rendered = provider.render_body_for_test("rust", None);
    assert_eq!(rendered["size"], "5", "an absent limit falls back to top_k");
}

#[test]
fn a_custom_body_replaces_the_default_and_keeps_placeholders() {
    let settings = configured(&[
        (ENV_URL, "https://search.example/api"),
        (ENV_BODY, r#"{"query":"{{query}}","count":5}"#),
    ]);
    assert_eq!(settings.body, json!({"query": "{{query}}", "count": 5}));
}

#[test]
fn the_reply_mapping_is_configurable_per_field() {
    let url_field = format!("{ENV_FIELD_PREFIX}URL");
    let title_field = format!("{ENV_FIELD_PREFIX}TITLE");
    let settings = configured(&[
        (ENV_URL, "https://search.example/api"),
        (ENV_RESULTS_PATH, "Response.Pages"),
        (url_field.as_str(), "jump_url, url"),
        (title_field.as_str(), ""),
    ]);
    assert_eq!(
        settings.results_path,
        Some(vec!["Response".to_owned(), "Pages".to_owned()])
    );
    assert_eq!(settings.url_fields, vec!["jump_url", "url"]);
    assert_eq!(
        settings.title_fields,
        vec!["title", "name"],
        "an empty override keeps the default"
    );
}
