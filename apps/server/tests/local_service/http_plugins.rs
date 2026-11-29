use super::{TOKEN, get, loopback, request};
use agent_plugin_http::HttpRegistrar;
use axum::{
    extract::Path,
    http::{Method, StatusCode},
};
use cordis_rs::{ApplyContext, FiberState, InjectSpec, Plugin};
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

    async fn apply(&self, ctx: ApplyContext, (http, fail): &Self::Input) -> io::Result<()> {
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
    assert_eq!(failed.ready().await.unwrap().state, FiberState::Failed);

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
    assert_eq!(duplicate.ready().await.unwrap().state, FiberState::Failed);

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
            .starts_with("HTTP/1.1 405")
    );
    assert!(get(addr, "/health", "").await.starts_with("HTTP/1.1 200"));

    let missing = get(addr, "/webhook-missing", &authorized).await;
    assert!(missing.starts_with("HTTP/1.1 404"));
    assert!(missing.ends_with(r#"{"plugin":"missing"}"#));
    let missing_text = get(addr, "/webhook-missing-text", &authorized).await;
    assert!(missing_text.starts_with("HTTP/1.1 404"));
    assert!(missing_text.ends_with("plugin resource missing"));
    let wrong_method = request(addr, "POST", "/health", &authorized, "").await;
    assert!(wrong_method.contains(r#""code":"invalid_request""#));
    assert!(wrong_method.to_ascii_lowercase().contains("allow:"));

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
