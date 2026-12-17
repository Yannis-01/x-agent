//! 验证独立维护凭据的精确范围、轮换和失败处理。

use super::*;
use axum::http::{HeaderValue, header};

#[test]
fn only_status_list_and_the_bound_acknowledgement_can_use_the_secret() {
    let directory = tempfile::tempdir().unwrap();
    let lock = Arc::new(super::super::lock_data_dir(directory.path()).unwrap());
    let notice = super::super::maintenance_notice::MaintenanceNotice::open_primary_fault(
        directory.path(),
        lock.clone(),
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    )
    .unwrap();
    let path = notice.acknowledgement_path();
    let (publish, notices) = MaintenanceNotices::channel(None);
    let credentials = MaintenanceCredentials::new("127.0.0.1:8765".parse().unwrap(), notices, lock);
    let mut headers = HeaderMap::new();
    credentials
        .token
        .renew_with(|_, token, _| {
            headers.insert(
                header::AUTHORIZATION,
                HeaderValue::from_str(&format!("Bearer {token}")).unwrap(),
            );
            Ok(())
        })
        .unwrap();
    assert!(!credentials.authorizes(&Method::POST, &path, &headers));
    publish.send_replace(Some(notice));
    for (method, route) in [
        (Method::GET, "/api/v1/status"),
        (Method::GET, LIST_PATH),
        (Method::POST, &path),
    ] {
        assert!(credentials.authorizes(&method, route, &headers));
    }
    for (method, route) in [
        (Method::POST, "/api/v1/status/stop"),
        (Method::POST, "/api/v1/plugins/example/emergency-revoke"),
        (Method::GET, "/api/v1/recovery"),
        (Method::GET, "/api/v1/capabilities"),
        (Method::GET, "/api/v1/sessions"),
        (Method::POST, "/api/v1/notifications/stale/acknowledge"),
        (Method::GET, &path),
    ] {
        assert!(!credentials.authorizes(&method, route, &headers));
    }
    headers.insert("sec-fetch-site", "same-origin".parse().unwrap());
    assert!(!credentials.authorizes(&Method::GET, LIST_PATH, &headers));
    headers.remove("sec-fetch-site");
    let mut rejected = HeaderMap::new();
    credentials
        .token
        .renew_with(|_, token, _| {
            rejected.insert(
                header::AUTHORIZATION,
                format!("Bearer {token}").parse().unwrap(),
            );
            Err(io::Error::other("test store unavailable"))
        })
        .unwrap_err();
    assert!(credentials.authorizes(&Method::GET, LIST_PATH, &headers));
    assert!(!credentials.authorizes(&Method::GET, LIST_PATH, &rejected));
}

#[tokio::test]
async fn native_scoped_token_can_acknowledge_without_authenticated_database() {
    use crate::{
        ServerState,
        service::{
            ServiceState,
            access::{self, LocalAccess},
            maintenance_notice::MaintenanceNotice,
            rate_limit::TokenBucket,
        },
    };
    use axum::{
        Extension,
        body::{Body, to_bytes},
        http::{Request, StatusCode},
        middleware,
    };
    use serde_json::{Value, json};
    use tower::ServiceExt;

    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let lease = Arc::new(super::super::lock_data_dir(root).unwrap());
    let notice = MaintenanceNotice::open(root, true, lease.clone())
        .unwrap()
        .unwrap();
    let visible = notice.pending().unwrap().unwrap();
    let path = notice.acknowledgement_path();
    let address: SocketAddr = "127.0.0.1:8765".parse().unwrap();
    let (_publish, notices) = MaintenanceNotices::channel(Some(notice));
    let credentials = MaintenanceCredentials::new(address, notices.clone(), lease.clone());
    let mut authorization = HeaderValue::from_static("unused");
    credentials
        .token
        .renew_with(|_, secret, _| {
            authorization = HeaderValue::from_str(&format!("Bearer {secret}")).unwrap();
            Ok(())
        })
        .unwrap();
    let state = ServerState::with_auth_token("administrator");
    let (_stop, shutdown) = watch::channel(false);
    let access = LocalAccess::new(
        address,
        state.clone(),
        TokenBucket::new(
            &codeagent_plugin_configuration_and_feature_flags::Profile::default().rate_limit,
        )
        .unwrap(),
        true,
        lease,
        shutdown,
    )
    .with_maintenance_credentials(Some(credentials));
    // 与生产装配一致：维护模式下业务通知路由由插件的维护告警入口接管。
    let app = crate::router(state.clone())
        .merge(crate::notifications::maintenance_routes(state).into_router())
        .layer(Extension(notices))
        .layer(Extension(ServiceState::Maintenance))
        .layer(middleware::from_fn(move |req, next| {
            access::check(access.clone(), req, next)
        }));
    let request = |method, path: &str, body: Body| {
        Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, "127.0.0.1:8765")
            .header(header::AUTHORIZATION, authorization.clone())
            .header(header::CONTENT_TYPE, "application/json")
            .body(body)
            .unwrap()
    };
    let status = app
        .clone()
        .oneshot(request(Method::GET, "/api/v1/status", Body::empty()))
        .await
        .unwrap();
    assert_eq!(status.status(), StatusCode::OK);
    let status: Value =
        serde_json::from_slice(&to_bytes(status.into_body(), 2048).await.unwrap()).unwrap();
    assert_eq!(status["status"], "maintenance");
    assert_eq!(status["can_stop"], false);
    for forbidden in [
        "/api/v1/capabilities",
        "/api/v1/recovery",
        "/api/v1/sessions",
    ] {
        let rejected = app
            .clone()
            .oneshot(request(Method::GET, forbidden, Body::empty()))
            .await
            .unwrap();
        assert_eq!(rejected.status(), StatusCode::UNAUTHORIZED);
    }
    let page = app
        .clone()
        .oneshot(request(Method::GET, LIST_PATH, Body::empty()))
        .await
        .unwrap();
    assert_eq!(page.status(), StatusCode::OK);
    let submit = json!({"event_id":visible.event_id,"resource_version":visible.resource_version,
        "request_id":"req","idempotency_key":"key"})
    .to_string();
    let mut browser = request(Method::POST, &path, Body::from(submit.clone()));
    browser
        .headers_mut()
        .insert(header::ORIGIN, "http://127.0.0.1:8765".parse().unwrap());
    assert_eq!(
        app.clone().oneshot(browser).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    let finalized = app
        .oneshot(request(Method::POST, &path, Body::from(submit)))
        .await
        .unwrap();
    assert_eq!(finalized.status(), StatusCode::OK);
}
