//! `session-media` 的装配测试：插件发布 `SessionMediaService`，写入与读取走真实落盘
//! （Test Design T20）。

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use codeagent_plugin_session_management::ContextServiceSnapshot;
use codeagent_plugin_session_management::codeagent::session_media::path::parse_media_uri;
use codeagent_plugin_session_management::plugin::codeagent::session_media::{
    SessionMediaConfig, SessionMediaPlugin,
};
use context_management_contracts::SessionId;
use context_management_contracts::session::service::SessionMediaService;
use context_management_contracts::session::session_media::MediaType;
use cordis_plugin_sdk::{FiberHandle, Runtime, Service};
use tokio::runtime::Handle;

const SID: &str = "11111111-1111-4111-8111-111111111111";

struct Mounted {
    runtime: Runtime,
    _fiber: FiberHandle,
}

impl Mounted {
    async fn start(config_home: &Path) -> Self {
        let runtime = Runtime::new(Handle::current());
        let fiber = runtime
            .context()
            .plugin(
                SessionMediaPlugin,
                SessionMediaConfig {
                    config_home: config_home.to_owned(),
                    enforce_interval: Some(Duration::from_millis(20_u64)),
                },
            )
            .await
            .expect("mount session-media");
        Self {
            runtime,
            _fiber: fiber,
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
            .join(parsed.id)
            .is_file()
    );
}
