use super::{TOKEN, get, loopback, request};
use agent_plugin_http::{ApiError, ApiErrorCode, HttpRegistrar, RequestDirectory};
use axum::{
    extract::{OriginalUri, Path},
    http::{Method, StatusCode},
};
use cordis_rs::{FiberState, InjectSpec, Plugin, PluginRunContext};
use core_bootstrap::LocalService;
use core_contracts::PluginId;
use std::{convert::Infallible, io, sync::Arc, time::Duration};
use tokio::{
    sync::{Notify, Semaphore, oneshot},
    time::timeout,
};

#[derive(Clone)]
struct WebhookPlugin {
    registered: Arc<Notify>,
    finish_apply: Arc<Semaphore>,
}

impl Plugin for WebhookPlugin {
    type Config = (HttpRegistrar, bool);
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "test.webhook"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, ctx: PluginRunContext, (http, fail): &Self::Input) -> io::Result<()> {
        http.register(
            &ctx,
            Method::POST,
            "/webhook/{provider}",
            |Path(provider): Path<String>| async move { provider },
        )?;
        http.register(&ctx, Method::POST, "/health", || async {
            StatusCode::NO_CONTENT
        })?;
        http.register(&ctx, Method::GET, "/webhook-missing", || async {
            (
                StatusCode::NOT_FOUND,
                axum::Json(serde_json::json!({"plugin": "missing"})),
            )
        })?;
        http.register(&ctx, Method::GET, "/webhook-missing-text", || async {
            (StatusCode::NOT_FOUND, "plugin resource missing")
        })?;
        http.register(&ctx, Method::GET, "/webhook-missing-api", || async {
            Err::<StatusCode, _>(ApiError::not_found(
                "webhook.record_not_found",
                "Webhook record not found",
            ))
        })?;
        http.register(
            &ctx,
            Method::GET,
            "/api/v2/workspaces/{id}",
            |OriginalUri(uri): OriginalUri| async move {
                let error = ApiError::new(
                    StatusCode::NOT_FOUND,
                    ApiErrorCode::NotFound,
                    "Workspace not found",
                )
                .unwrap()
                .with_request_path(uri.path());
                Err::<StatusCode, _>(error)
            },
        )?;
        http.register(
            &ctx,
            Method::GET,
            "/plugin-directory",
            |directory: RequestDirectory| async move {
                directory.as_path().to_string_lossy().into_owned()
            },
        )?;
        http.register(
            &ctx,
            Method::GET,
            "/plugin-directory/{session}",
            |directory: RequestDirectory| async move {
                directory.as_path().to_string_lossy().into_owned()
            },
        )?;
        if *fail {
            return Err(io::Error::other("test initialization failed"));
        }
        self.registered.notify_one();
        self.finish_apply.acquire().await.unwrap().forget();
        Ok(())
    }
}

#[tokio::test]
async fn http_routes_follow_a_cordis_plugin_on_the_running_listener() {
    let directory = tempfile::tempdir().unwrap();
    const SESSION: &str = "01234567-89ab-cdef-0123-456789abcdef";
    let mut service = LocalService::open(directory.path(), loopback(), TOKEN)
        .await
        .unwrap();
    let plugin = WebhookPlugin {
        registered: Arc::new(Notify::new()),
        finish_apply: Arc::new(Semaphore::new(1)),
    };
    let failed = service
        .mount_http_plugin(PluginId::from("failed-webhook"), plugin.clone(), |http| {
            (http, true)
        })
        .await
        .unwrap();
    assert!(matches!(
        failed.ready().await,
        Err(cordis_rs::LifecycleError::ActivationFailed(_))
    ));

    let fiber = service
        .mount_http_plugin(PluginId::from("webhook"), plugin.clone(), |http| {
            (http, false)
        })
        .await
        .unwrap();
    assert_eq!(fiber.ready().await.unwrap().state, FiberState::Active);
    plugin.registered.notified().await;

    // An equivalent template and method cannot be registered by a second plugin.
    let duplicate = service
        .mount_http_plugin(
            PluginId::from("duplicate-webhook"),
            plugin.clone(),
            |http| (http, false),
        )
        .await
        .unwrap();
    assert!(matches!(
        duplicate.ready().await,
        Err(cordis_rs::LifecycleError::ActivationFailed(_))
    ));

    let addr = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let serve = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));
    let authorized = format!("Authorization: Bearer {TOKEN}\r\n");
    let path = "/webhook/github";

    assert!(
        request(addr, "POST", path, "", "")
            .await
            .starts_with("HTTP/1.1 401")
    );
    let response = request(addr, "POST", path, &authorized, "").await;
    assert!(response.starts_with("HTTP/1.1 200"));
    assert!(response.ends_with("github"));
    assert!(
        request(addr, "POST", "/health", &authorized, "")
            .await
            .starts_with("HTTP/1.1 204")
    );
    assert!(get(addr, "/health", "").await.starts_with("HTTP/1.1 200"));

    let missing = get(addr, "/webhook-missing", &authorized).await;
    assert!(missing.starts_with("HTTP/1.1 404"));
    assert!(missing.ends_with(r#"{"plugin":"missing"}"#));
    let missing_text = get(addr, "/webhook-missing-text", &authorized).await;
    assert!(missing_text.starts_with("HTTP/1.1 404"));
    assert!(missing_text.ends_with("plugin resource missing"));
    let api_error = get(addr, "/webhook-missing-api", &authorized).await;
    assert!(api_error.starts_with("HTTP/1.1 404"));
    let (_, body) = api_error.split_once("\r\n\r\n").unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(body).unwrap(),
        serde_json::json!({"error": {
            "code": "not_found",
            "error_code": "webhook.record_not_found",
            "message": "Webhook record not found"
        }})
    );
    let missing_workspace = get(addr, "/api/v2/workspaces/missing", &authorized).await;
    assert!(missing_workspace.starts_with("HTTP/1.1 404"));
    let (_, body) = missing_workspace.split_once("\r\n\r\n").unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(body).unwrap(),
        serde_json::json!({"error": {
            "code": "not_found",
            "error_code": "workspace.not_found",
            "message": "Workspace not found"
        }})
    );
    let wrong_method = request(addr, "PUT", "/health", &authorized, "").await;
    assert!(wrong_method.contains(r#""code":"invalid_request""#));
    assert!(wrong_method.to_ascii_lowercase().contains("allow:"));

    let expected = std::env::current_dir().unwrap().join("explicit");
    let query = get(
        addr,
        "/plugin-directory?directory=explicit&workspace=ignored",
        &authorized,
    )
    .await;
    assert!(query.starts_with("HTTP/1.1 200"));
    assert!(query.ends_with(expected.to_str().unwrap()));
    let headers = format!("{authorized}x-codeagent-directory: some%20directory\r\n");
    let header = get(addr, "/plugin-directory?workspace=ignored", &headers).await;
    assert!(header.starts_with("HTTP/1.1 200"));
    assert!(
        header.ends_with(
            std::env::current_dir()
                .unwrap()
                .join("some directory")
                .to_str()
                .unwrap()
        )
    );
    let workspace = get(
        addr,
        "/plugin-directory?workspace=directory-test",
        &authorized,
    )
    .await;
    assert!(workspace.starts_with("HTTP/1.1 200"));
    let startup_directory = std::env::current_dir().unwrap();
    assert!(workspace.ends_with(startup_directory.to_str().unwrap()));
    let session = get(addr, &format!("/plugin-directory/{SESSION}"), &authorized).await;
    assert!(session.starts_with("HTTP/1.1 200"));
    assert!(session.ends_with(startup_directory.to_str().unwrap()));
    let invalid = get(
        addr,
        "/plugin-directory?directory=%2e%2e%2foutside",
        &authorized,
    )
    .await;
    assert!(invalid.starts_with("HTTP/1.1 400"));
    assert!(invalid.contains(r#""code":"invalid_request""#));
    let unrelated = request(
        addr,
        "POST",
        "/webhook/github?directory=..",
        &authorized,
        "",
    )
    .await;
    assert!(unrelated.starts_with("HTTP/1.1 200"));

    let restart = {
        let fiber = fiber.clone();
        tokio::spawn(async move { fiber.restart().await })
    };
    timeout(Duration::from_secs(5), plugin.registered.notified())
        .await
        .unwrap();
    assert!(
        request(addr, "POST", path, &authorized, "")
            .await
            .starts_with("HTTP/1.1 404")
    );
    plugin.finish_apply.add_permits(1);
    assert_eq!(restart.await.unwrap().unwrap().state, FiberState::Active);
    assert!(
        request(addr, "POST", path, &authorized, "")
            .await
            .starts_with("HTTP/1.1 200")
    );
    assert!(fiber.dispose().await.unwrap().cleanup_failures.is_empty());
    let response = request(addr, "POST", path, &authorized, "").await;
    assert!(response.starts_with("HTTP/1.1 404"));
    assert!(response.contains("application/json; charset=utf-8"));
    assert!(response.contains(r#""error_code":"server.route_not_found""#));

    stop.send(()).unwrap();
    timeout(Duration::from_secs(5), serve)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}
