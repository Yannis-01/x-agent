mod support;

use axum::{
    Json, Router,
    body::Body,
    extract::State,
    http::{HeaderMap, StatusCode, Uri},
    response::{IntoResponse, Response},
    routing::get,
};
use codeagent_flaghub_sdk::{Client, RefreshOutcome, attribute_store::Values};
use serde_json::{Value, json};
use std::{
    fs,
    sync::{Arc, Mutex},
};
use tempfile::tempdir;
use tokio::net::TcpListener;

#[derive(Debug, PartialEq)]
struct Request {
    path: String,
    query: Option<String>,
    bearer: Option<String>,
    token: Option<String>,
}

struct Fixture {
    version: Value,
    config: Value,
    status: StatusCode,
    /// Serve the configuration as a chunked body without Content-Length.
    chunked: bool,
    requests: Vec<Request>,
}

impl Fixture {
    fn new() -> Self {
        Self {
            version: json!(2),
            config: configuration(2, "true"),
            status: StatusCode::OK,
            chunked: false,
            requests: Vec::new(),
        }
    }
}

fn configuration(version: u64, enabled: &str) -> Value {
    json!({
        "version": version,
        "features": {
            "preview": {"defaultValue": enabled, "valueType": "boolean", "rules": []}
        },
        "savedGroups": {},
        "experiments": {}
    })
}

async fn response(
    State(fixture): State<Arc<Mutex<Fixture>>>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let mut fixture = fixture.lock().unwrap();
    let header = |name: &str| {
        headers
            .get(name)
            .map(|value| value.to_str().unwrap().to_owned())
    };
    fixture.requests.push(Request {
        path: uri.path().into(),
        query: uri.query().map(str::to_owned),
        bearer: header("authorization"),
        token: header("x-auth-token"),
    });
    if uri.path().ends_with("/version") {
        return Json(json!({"data": fixture.version})).into_response();
    }
    if fixture.status != StatusCode::OK {
        return fixture.status.into_response();
    }
    if fixture.chunked {
        // `Json` sets Content-Length, so rebuild the payload as a stream of three chunks.
        let bytes = json!({"data": fixture.config}).to_string().into_bytes();
        let (front, rest) = bytes.split_at(bytes.len() / 3);
        let (middle, back) = rest.split_at(rest.len() / 2);
        let chunks = [front, middle, back].map(|slice| Ok::<_, std::io::Error>(slice.to_vec()));
        return Response::builder()
            .header("content-type", "application/json")
            .body(Body::from_stream(tokio_stream::iter(chunks)))
            .unwrap();
    }
    Json(json!({"data": fixture.config})).into_response()
}

#[tokio::test]
async fn version_auth_cache_and_empty_payload_follow_the_wire_contract() {
    let fixture = Arc::new(Mutex::new(Fixture::new()));
    let app = Router::new()
        .route("/enterprise/ff/config", get(response))
        .route("/enterprise/ff/config/version", get(response))
        .with_state(fixture.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/enterprise/", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let temp = tempdir().unwrap();
    let cache = temp.path().join("feature-flag-cache.json");
    let mut legacy = configuration(1, "false");
    legacy["features"]["preview"]["keyName"] = json!("preview");
    legacy["lastRefreshAt"] = json!("2026-11-25T10:00:00.000Z");
    fs::write(&cache, legacy.to_string()).unwrap();
    let client = Client::new(Some(&url), Some("project-fixture-key"), Some(cache.clone())).unwrap();
    let eval = |client: &Client| {
        client
            .evaluate("preview", &Values::new())
            .unwrap()
            .decoded_value()
            .unwrap()
    };
    assert_eq!(eval(&client), json!(false));

    assert_eq!(
        client.refresh(Some("user-fixture-token"), false).await,
        RefreshOutcome::Updated
    );
    assert_eq!(eval(&client), json!(true));
    {
        let state = fixture.lock().unwrap();
        assert_eq!(state.requests.len(), 2);
        assert_eq!(state.requests[0].path, "/enterprise/ff/config/version");
        assert_eq!(state.requests[0].query, None);
        assert_eq!(state.requests[1].path, "/enterprise/ff/config");
        assert_eq!(state.requests[1].query.as_deref(), Some("version=1"));
        assert!(state.requests.iter().all(|request| {
            request.bearer.as_deref() == Some("Bearer project-fixture-key")
                && request.token.is_none()
        }));
    }
    let disk = fs::read(&cache).unwrap();
    let snapshot: Value = serde_json::from_slice(&disk).unwrap();
    assert_eq!(snapshot["version"], json!(2_u64));
    assert_eq!(snapshot["features"]["preview"]["keyName"], "preview");
    let timestamp = snapshot["lastRefreshAt"].as_str().unwrap();
    assert_eq!(timestamp.len(), 24);
    assert!(timestamp.ends_with('Z'));
    assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1);
    assert_eq!(eval(&Client::offline(Some(cache.clone()))), json!(true));

    assert_eq!(client.refresh(None, false).await, RefreshOutcome::Unchanged);
    assert_eq!(fixture.lock().unwrap().requests.len(), 3);
    {
        let mut state = fixture.lock().unwrap();
        state.version = json!(3_u64);
        state.status = StatusCode::NOT_MODIFIED;
    }
    assert_eq!(client.refresh(None, false).await, RefreshOutcome::Unchanged);
    {
        let mut state = fixture.lock().unwrap();
        state.status = StatusCode::OK;
        state.config = json!({"version": 3_u64, "features": {}});
    }
    assert_eq!(client.refresh(None, false).await, RefreshOutcome::Empty);
    assert_eq!(eval(&client), json!(true));
    assert_eq!(fs::read(&cache).unwrap(), disk);

    fixture.lock().unwrap().status = StatusCode::SERVICE_UNAVAILABLE;
    assert_eq!(
        client.refresh(None, false).await,
        RefreshOutcome::Unavailable
    );
    assert_eq!(eval(&client), json!(true));
    assert_eq!(fs::read(&cache).unwrap(), disk);

    fixture.lock().unwrap().status = StatusCode::UNAUTHORIZED;
    assert_eq!(
        client.refresh(None, false).await,
        RefreshOutcome::Unauthorized
    );
    fixture.lock().unwrap().version = json!("3");
    assert_eq!(
        client.refresh(None, false).await,
        RefreshOutcome::Unavailable
    );
    assert_eq!(fs::read(&cache).unwrap(), disk);

    let account_client = Client::new(Some(&url), None, Some(cache.clone())).unwrap();
    {
        let mut state = fixture.lock().unwrap();
        state.version = json!(2_u64);
        state.status = StatusCode::OK;
        state.config = configuration(2, "false");
    }
    assert_eq!(
        account_client.refresh(Some("rotated"), true).await,
        RefreshOutcome::Updated
    );
    {
        let state = fixture.lock().unwrap();
        for request in state.requests.iter().rev().take(2) {
            assert_eq!(request.token.as_deref(), Some("rotated"));
            assert_eq!(request.bearer, None);
            assert_eq!(request.query, None);
        }
    }
    assert_eq!(eval(&account_client), json!(false));
    server.abort();
    assert!(server.await.unwrap_err().is_cancelled());
    let offline = Client::new(Some(&url), None, Some(cache.clone())).unwrap();
    assert_eq!(
        offline.refresh(None, false).await,
        RefreshOutcome::Unavailable
    );
    assert_eq!(eval(&offline), json!(false));
    fs::write(&cache, "{broken").unwrap();
    assert!(
        Client::offline(Some(cache))
            .evaluate("preview", &Values::new())
            .is_none()
    );
}

#[tokio::test]
async fn api_options_and_credential_setters_apply_to_the_documented_endpoints() {
    use codeagent_flaghub_sdk::{FeatureFlagApiClient, FeatureFlagApiClientOptions};

    let fixture = Arc::new(Mutex::new(Fixture::new()));
    let app = Router::new()
        .route("/ff/config", get(response))
        .route("/ff/config/version", get(response))
        .with_state(fixture.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let api = FeatureFlagApiClient::new(FeatureFlagApiClientOptions {
        base_url,
        sdk_key: Some("project-fixture".into()),
        auth_token: Some("first-fixture".into()),
        timeout_ms: Some(1_500),
        max_response_bytes: None,
    })
    .unwrap();
    assert_eq!(api.fetch_version().await, Some(2));
    api.set_auth_token("next-fixture".into()).unwrap();
    api.set_sdk_key(String::new()).unwrap();
    assert_eq!(api.fetch_config(Some(1)).await.unwrap().version, 2);
    {
        let mut state = fixture.lock().unwrap();
        assert_eq!(
            state.requests[0].bearer.as_deref(),
            Some("Bearer project-fixture")
        );
        assert!(state.requests[0].token.is_none());
        assert!(state.requests[1].bearer.is_none());
        assert_eq!(state.requests[1].token.as_deref(), Some("next-fixture"));
        assert_eq!(state.requests[1].query.as_deref(), Some("version=1"));
        state.status = StatusCode::NOT_MODIFIED;
    }
    assert!(api.fetch_config(Some(2)).await.is_none());
    for missing in [Value::Null, json!({})] {
        {
            let mut state = fixture.lock().unwrap();
            state.status = StatusCode::OK;
            state.config = missing;
        }
        assert!(api.fetch_config(None).await.is_none());
    }
    fixture.lock().unwrap().status = StatusCode::UNAUTHORIZED;
    assert!(api.fetch_config(None).await.is_none());
    server.abort();
}

#[test]
fn backend_base_url_rejects_non_http_urls_and_embedded_request_parameters() {
    use codeagent_flaghub_sdk::{FeatureFlagApiClient, FeatureFlagApiClientOptions, InitError};

    for invalid in [
        "file:///enterprise",
        "http://fixture-user@127.0.0.1",
        "http://:fixture-password@127.0.0.1",
        "http://127.0.0.1?version=1",
        "http://127.0.0.1#fragment",
    ] {
        let result = FeatureFlagApiClient::new(FeatureFlagApiClientOptions {
            base_url: invalid.into(),
            ..Default::default()
        });
        assert!(matches!(result, Err(InitError::InvalidUrl)), "{invalid}");
    }
}

#[tokio::test]
async fn empty_cached_snapshot_still_fetches_the_same_version() {
    let fixture = Arc::new(Mutex::new(Fixture::new()));
    let (base_url, server) = support::serve(
        Router::new()
            .route("/ff/config", get(response))
            .route("/ff/config/version", get(response))
            .with_state(fixture.clone()),
    )
    .await;
    let temp = tempdir().unwrap();
    let cache = temp.path().join("feature-flag-cache.json");
    fs::write(
        &cache,
        json!({"version": 2_i64, "features": {}}).to_string(),
    )
    .unwrap();
    let client = Client::new(Some(&base_url), None, Some(cache)).unwrap();
    assert!(!client.has_snapshot());

    assert_eq!(client.refresh(None, false).await, RefreshOutcome::Updated);
    assert!(client.has_snapshot());
    assert_eq!(
        client
            .evaluate("preview", &Values::new())
            .and_then(|result| result.decoded_value()),
        Some(json!(true))
    );
    let requests = &fixture.lock().unwrap().requests;
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1].query, None);
    server.abort();
}

#[tokio::test]
async fn configured_timeout_can_exceed_the_default() {
    use codeagent_flaghub_sdk::{
        DEFAULT_TIMEOUT_MS, FeatureFlagApiClient, FeatureFlagApiClientOptions,
    };
    use std::time::Duration;

    let app = Router::new().route(
        "/ff/config/version",
        get(|| async {
            tokio::time::sleep(Duration::from_millis(DEFAULT_TIMEOUT_MS + 500_u64)).await;
            Json(json!({"data": 2_i64}))
        }),
    );
    let (base_url, server) = support::serve(app).await;
    let api = FeatureFlagApiClient::new(FeatureFlagApiClientOptions {
        base_url,
        timeout_ms: Some(20_000_u64),
        ..Default::default()
    })
    .unwrap();

    assert_eq!(api.fetch_version().await, Some(2));
    server.abort();
}

#[tokio::test]
async fn unauthorized_status_takes_precedence_over_the_response_body_limit() {
    use codeagent_flaghub_sdk::MAX_RESPONSE_BYTES;

    let app = Router::new()
        .route(
            "/ff/config/version",
            get(|| async { Json(json!({"data": 2_i64})) }),
        )
        .route(
            "/ff/config",
            get(|| async {
                (
                    StatusCode::UNAUTHORIZED,
                    vec![0_u8; MAX_RESPONSE_BYTES + 1_usize],
                )
            }),
        );
    let (base_url, server) = support::serve(app).await;
    let client = Client::new(Some(&base_url), Some("project-fixture-key"), None).unwrap();

    for _ in 0_u8..2 {
        assert_eq!(
            client.refresh(None, false).await,
            RefreshOutcome::Unauthorized
        );
    }
    assert!(!client.has_snapshot());
    server.abort();
}

#[tokio::test]
async fn denying_publication_preserves_the_memory_and_disk_snapshot() {
    let fixture = Arc::new(Mutex::new(Fixture::new()));
    let app = Router::new()
        .route("/ff/config", get(response))
        .route("/ff/config/version", get(response))
        .with_state(fixture.clone());
    let (base_url, server) = support::serve(app).await;
    let temp = tempdir().unwrap();
    let cache = temp.path().join("feature-flag-cache.json");
    let prior = configuration(1, "false").to_string();
    fs::write(&cache, &prior).unwrap();
    let client = Client::new(Some(&base_url), None, Some(cache.clone())).unwrap();
    let evaluate = |client: &Client| {
        client
            .evaluate("preview", &Values::new())
            .unwrap()
            .decoded_value()
            .unwrap()
    };

    let denied = client
        .refresh_with_guard(None, false, || {
            assert_eq!(fixture.lock().unwrap().requests.len(), 2);
            None::<()>
        })
        .await;
    assert_eq!(denied, RefreshOutcome::Unchanged);
    assert_eq!(evaluate(&client), json!(false));
    assert_eq!(fs::read_to_string(&cache).unwrap(), prior);

    let (client, published) = tokio::spawn(async move {
        let permit = Mutex::new(());
        let published = client
            .refresh_with_guard(None, false, || Some(permit.lock().unwrap()))
            .await;
        (client, published)
    })
    .await
    .unwrap();
    assert_eq!(published, RefreshOutcome::Updated);
    assert_eq!(evaluate(&client), json!(true));
    let stored: Value = serde_json::from_slice(&fs::read(&cache).unwrap()).unwrap();
    assert_eq!(stored["version"], json!(2_i64));
    server.abort();
}

#[tokio::test]
async fn oversized_configuration_bodies_are_rejected_as_unavailable() {
    use codeagent_flaghub_sdk::{FeatureFlagApiClient, FeatureFlagApiClientOptions};

    let fixture = Arc::new(Mutex::new(Fixture::new()));
    let app = Router::new()
        .route("/ff/config", get(response))
        .route("/ff/config/version", get(response))
        .with_state(fixture.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let api = FeatureFlagApiClient::new(FeatureFlagApiClientOptions {
        base_url,
        sdk_key: Some("project-fixture".into()),
        // The version envelope is 9 bytes; the configuration payload is far larger.
        max_response_bytes: Some(16),
        ..Default::default()
    })
    .unwrap();
    assert_eq!(api.fetch_version().await, Some(2));
    // With Content-Length the pre-check rejects the body before reading it.
    assert!(api.fetch_config(None).await.is_none());
    // Without Content-Length the chunked reader stops as soon as the cap is exceeded.
    fixture.lock().unwrap().chunked = true;
    assert!(api.fetch_config(None).await.is_none());
    assert_eq!(api.fetch_version().await, Some(2));
    server.abort();
}
