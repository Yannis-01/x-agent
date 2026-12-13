//! A real, workspace-bound session for scoped transport and event tests.
use super::builtin_runtime::BuiltinRuntime;
use super::event_scopes::EventScopesPlugin;
use codeagent_plugin_sdk_integration::sse_event_bus::SseEventBusService;
use context_management_contracts::session::service::SessionService;
use core_runtime_services::event_scopes::EventScopesService;
use std::sync::Arc;

pub(super) struct LiveSession {
    pub runtime: BuiltinRuntime,
    pub directory: tempfile::TempDir,
    pub workspace: std::path::PathBuf,
    pub session: String,
    pub scopes: Arc<EventScopesService>,
    pub bus: Arc<SseEventBusService>,
    pub session_service: Arc<SessionService>,
}

pub(super) async fn create() -> LiveSession {
    use codeagent_plugin_session_management::{
        codeagent::{
            session::config::SessionConfig, session_meta::SessionMetaConfig,
            transcript::Transcript, transcript_jsonl::JsonlStoreConfig,
        },
        plugin::codeagent::{
            session::SessionPlugin, session_meta::SessionMetaPlugin,
            transcript_jsonl::TranscriptJsonl,
        },
    };
    use context_management_contracts::{
        session::{CreateSessionParams, service::SessionMetaService},
        transcript::service::TranscriptService,
    };
    let directory = tempfile::tempdir().unwrap();
    let workspace = directory.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let config_home = directory.path().join("config");
    let mut runtime = BuiltinRuntime::new();
    let scopes = runtime
        .mount_service::<_, EventScopesService>(EventScopesPlugin, ())
        .await
        .unwrap();
    let bus = crate::mount_sse_event_bus(&mut runtime).await.unwrap();
    runtime
        .mount_service::<_, TranscriptService>(Transcript::new(), ())
        .await
        .unwrap();
    let backend = runtime
        .context()
        .plugin(TranscriptJsonl, JsonlStoreConfig::new(config_home.clone()))
        .await
        .unwrap();
    backend.ready().await.unwrap();
    runtime
        .mount_service::<_, SessionMetaService>(
            SessionMetaPlugin,
            SessionMetaConfig {
                config_home: Some(config_home.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let session_service = runtime
        .mount_service::<_, SessionService>(
            SessionPlugin,
            SessionConfig {
                config_home,
                brand: "fixture".into(),
            },
        )
        .await
        .unwrap();
    let params = CreateSessionParams {
        cwd: Some(workspace.clone()),
        ..Default::default()
    };
    let handle = runtime
        .context()
        .get::<SessionService>()
        .unwrap()
        .call_async(move |service, _| async move { service.api.create_session(params).await })
        .await
        .unwrap()
        .unwrap();
    let session = handle.context.session_id.as_str().to_owned();

    LiveSession {
        runtime,
        directory,
        workspace,
        session,
        scopes,
        bus,
        session_service,
    }
}
