use super::*;
use crate::{
    ServerState,
    device_credentials::{TokenScope, create_credentials},
    service::{access, rate_limit::TokenBucket},
};
use axum::{
    body::{Body, to_bytes},
    http::{Method, StatusCode, header},
};
use codeagent_plugin_configuration_and_feature_flags::Profile;
use codeagent_plugin_session_management::storage::SqliteStore;
use std::{sync::Arc, time::Duration};
use tower::ServiceExt;

#[tokio::test]
async fn credential_routes_keep_local_authorization_and_response_contract() {
    let store = SqliteStore::open_in_memory().unwrap();
    let credentials = create_credentials(store.clone()).unwrap();
    credentials
        .register_device("device", "local-user", "keychain:fixture")
        .unwrap();
    let issue = || {
        credentials
            .issue_token("device", &[TokenScope::Read], Duration::from_secs(60))
            .unwrap()
    };
    let first = issue();
    let second = issue();
    let mut state = ServerState::with_storage(store);
    state.auth_token = Some("launcher-fixture".into());
    state.devices = Some(credentials.clone());
    let (sent, digests) = std::sync::mpsc::channel();
    state.host.resident = Some(crate::service::host_activity::ResidentDevice {
        device_id: "device".into(),
        logout: Arc::new(move |digest| {
            sent.send(digest.to_owned()).unwrap();
            Err(std::io::Error::other("fixture discovery unavailable"))
        }),
    });
    let (stop, signal) = watch::channel(false);
    let address = "127.0.0.1:8765".parse().unwrap();
    let access = LocalAccess::new(
        address,
        state,
        TokenBucket::new(&Profile::default().rate_limit).unwrap(),
        false,
        Arc::new(tempfile::tempfile().unwrap()),
        signal.clone(),
    );
    let app = routes(Some(credentials.clone()), signal)
        .into_router()
        .layer(middleware::from_fn(move |request, next| {
            access::check(access.clone(), request, next)
        }));
    let send = |method, path: &'static str, secret: &str, body: String| {
        app.clone().oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header(header::HOST, "127.0.0.1:8765")
                .header(header::AUTHORIZATION, format!("Bearer {secret}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body))
                .unwrap(),
        )
    };
    const DEVICE: &str = "/api/v1/auth/devices/device/revoke";
    let response = send(
        Method::POST,
        DEVICE,
        first.expose_secret(),
        r#"{"confirm":true}"#.into(),
    )
    .await
    .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let response = send(Method::POST, LOGOUT, "launcher-fixture", "{}".into())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let response = send(
        Method::POST,
        DEVICE,
        "launcher-fixture",
        r#"{"confirm":false}"#.into(),
    )
    .await
    .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let error: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 2048).await.unwrap()).unwrap();
    assert_eq!(error["detail"], "device revocation requires confirmation");
    assert_eq!(
        send(
            Method::POST,
            LOGOUT,
            first.expose_secret(),
            r#"{"unexpected":true}"#.into()
        )
        .await
        .unwrap()
        .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        send(Method::POST, LOGOUT, first.expose_secret(), " ".repeat(129))
            .await
            .unwrap()
            .status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );
    assert_eq!(
        send(Method::GET, LOGOUT, "launcher-fixture", String::new())
            .await
            .unwrap()
            .status(),
        StatusCode::METHOD_NOT_ALLOWED
    );
    assert!(digests.try_recv().is_err());
    let response = send(Method::POST, LOGOUT, first.expose_secret(), "{}".into())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        digests.try_recv().unwrap(),
        crate::device_credentials::token_digest(first.expose_secret())
    );
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    assert!(
        credentials
            .authenticate(first.expose_secret(), TokenScope::Read)
            .unwrap()
            .is_none()
    );
    assert!(
        credentials
            .authenticate(second.expose_secret(), TokenScope::Read)
            .unwrap()
            .is_some()
    );
    let response = send(
        Method::POST,
        DEVICE,
        "launcher-fixture",
        r#"{"confirm":true}"#.into(),
    )
    .await
    .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert!(
        credentials
            .authenticate(second.expose_secret(), TokenScope::Read)
            .unwrap()
            .is_none()
    );
    assert!(digests.try_recv().is_err());
    stop.send_replace(true);
    assert_eq!(
        send(
            Method::POST,
            DEVICE,
            "launcher-fixture",
            r#"{"confirm":true}"#.into()
        )
        .await
        .unwrap()
        .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
}
