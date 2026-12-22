//! `session-media` 的装配测试：插件发布 `SessionMediaService`，写入与读取走真实落盘
//! （Test Design T20）。

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use agent_plugin_http::Method;
use codeagent_plugin_session_management::ContextServiceSnapshot;
use codeagent_plugin_session_management::codeagent::event_envelope::envelope_for;
use codeagent_plugin_session_management::codeagent::session_media::path::parse_media_uri;
use codeagent_plugin_session_management::plugin::codeagent::session_media::{
    SessionMediaConfig, SessionMediaPlugin,
};
use context_management_contracts::SessionId;
use context_management_contracts::session::service::{SessionClosedEvent, SessionMediaService};
use context_management_contracts::session::session::{SessionCloseReason, SessionClosedPayload};
use context_management_contracts::session::session_media::MediaType;
use cordis_plugin_sdk::{FiberHandle, Runtime, Service};
use tokio::runtime::Handle;

use super::support;
use super::support::http::{self, RecordedRoutes};
use super::support::{FakeSession, FakeSessionPlugin};

const SID: &str = "11111111-1111-4111-8111-111111111111";

struct Mounted {
    runtime: Runtime,
    _fiber: FiberHandle,
    routes: RecordedRoutes,
}

impl Mounted {
    async fn start(config_home: &Path) -> Self {
        Self::mount(config_home, None).await
    }

    async fn start_with_session(config_home: &Path, session: Arc<FakeSession>) -> Self {
        Self::mount(config_home, Some(session)).await
    }

    async fn mount(config_home: &Path, session: Option<Arc<FakeSession>>) -> Self {
        let runtime = Runtime::new(Handle::current());
        let routes = RecordedRoutes::default();
        if let Some(session) = session {
            runtime
                .context()
                .plugin(FakeSessionPlugin, session)
                .await
                .expect("mount fake session");
        }
        runtime
            .context()
            .plugin(
                support::http::FakeHttpPlugin {
                    routes: routes.clone(),
                },
                (),
            )
            .await
            .expect("mount fake http server");
        let fiber = runtime
            .context()
            .plugin(
                SessionMediaPlugin,
                SessionMediaConfig {
                    config_home: config_home.to_owned(),
                    enforce_interval: Some(Duration::from_millis(20_u64)),
                    event_writer: Default::default(),
                },
            )
            .await
            .expect("mount session-media");
        assert!(
            http::wait_for_routes(&routes, 2_usize).await,
            "session-media did not register its endpoints"
        );
        Self {
            runtime,
            _fiber: fiber,
            routes,
        }
    }

    fn media(&self) -> Arc<SessionMediaService> {
        self.runtime
            .context()
            .service_snapshot::<SessionMediaService>()
            .expect("session-media service")
    }
}

#[tokio::test]
async fn publishes_service_and_round_trips_media() {
    let home = tempfile::tempdir().expect("temp home");
    let directory = home.path().join("projects").join("project").join(SID);
    std::fs::create_dir_all(&directory).expect("session directory");
    let mounted = Mounted::start(home.path()).await;
    assert_eq!(SessionMediaService::NAME, "codeagent.context.session-media");
    let session = SessionId::new(SID);
    let media = mounted.media();
    let path = media
        .api
        .to_media(&session, MediaType::Image, Some("png"), b"hello")
        .await
        .expect("write");
    assert_eq!(
        media
            .api
            .load_media(&session, path.0.as_str())
            .await
            .expect("load"),
        b"hello"
    );
    assert_eq!(
        media
            .api
            .get_media(&session, path.0.as_str())
            .await
            .expect("metadata")
            .size_bytes,
        5_u64
    );
    assert_eq!(
        media
            .api
            .load_media_with_cache(&session, path.0.as_str())
            .await
            .expect("cache"),
        b"hello"
    );
    let parsed = parse_media_uri(&session, &path.0).expect("media path");
    assert!(
        directory
            .join("media")
            .join("image")
            .join(&parsed.id)
            .is_file()
    );
    let (status, list) = http::call(
        &mounted.routes,
        (Method::GET, "/api/v2/session/{sessionID}/media"),
        &format!("/api/v2/session/{SID}/media"),
        None,
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(list["items"].as_array().expect("items").len(), 1_usize);
    let (status, item) = http::call(
        &mounted.routes,
        (
            Method::GET,
            "/api/v2/session/{sessionID}/media/{type}/{mediaID}",
        ),
        &format!("/api/v2/session/{SID}/media/image/{}", parsed.id),
        None,
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(item["path"], path.0);
    assert_eq!(item["type"], "image");
    assert_eq!(item["size_bytes"], 5.0);
    let (status, _) = http::call(
        &mounted.routes,
        (Method::GET, "/api/v2/session/{sessionID}/media"),
        &format!("/api/v2/session/{SID}/media?type=unknown"),
        None,
    )
    .await;
    assert_eq!(status, 400);
}

#[tokio::test]
async fn closing_a_session_clears_its_cache() {
    let home = tempfile::tempdir().expect("temp home");
    let directory = home.path().join("projects").join("project").join(SID);
    std::fs::create_dir_all(&directory).expect("session directory");
    let mounted = Mounted::start(home.path()).await;
    let session = SessionId::new(SID);
    let media = mounted.media();
    let path = media
        .api
        .to_media(&session, MediaType::Image, Some("png"), b"hello")
        .await
        .expect("write");
    media
        .api
        .load_media(&session, path.0.as_str())
        .await
        .expect("load");
    mounted
        .runtime
        .context()
        .emit::<SessionClosedEvent>(envelope_for::<SessionClosedEvent, _>(
            &session.clone(),
            SessionClosedPayload {
                cwd: Some(std::path::PathBuf::from(".")),
                reason: SessionCloseReason::Other,
                parent_session_id: None,
                parent_type: None,
            },
        ))
        .expect("emit closed");
    assert_eq!(
        media
            .api
            .load_media_with_cache(&session, path.0.as_str())
            .await
            .expect_err("cleared"),
        context_management_contracts::session::session_media::MediaError::CacheMiss
    );
}

#[tokio::test]
async fn media_endpoints_reject_unknown_and_failed_session_checks() {
    let home = tempfile::tempdir().expect("temp home");
    let unknown = Mounted::start_with_session(home.path(), Arc::new(FakeSession::new())).await;
    let (status, body) = http::call(
        &unknown.routes,
        (Method::GET, "/api/v2/session/{sessionID}/media"),
        &format!("/api/v2/session/{SID}/media"),
        None,
    )
    .await;
    assert_eq!(status, 404, "{body}");
    assert_eq!(body["error"]["error_code"], "session.not_found");

    let failing = Arc::new(FakeSession::new());
    failing.fail_session_exists();
    let failed = Mounted::start_with_session(home.path(), failing).await;
    let (status, body) = http::call(
        &failed.routes,
        (Method::GET, "/api/v2/session/{sessionID}/media"),
        &format!("/api/v2/session/{SID}/media"),
        None,
    )
    .await;
    assert_eq!(status, 500, "{body}");
}
