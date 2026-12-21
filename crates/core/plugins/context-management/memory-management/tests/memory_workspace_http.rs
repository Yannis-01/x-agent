//! SDV for /api/v2/memory/files GET/DELETE routes, auth, pagination and deletion.
mod support;

use std::{
    fs,
    path::PathBuf,
    sync::{Arc, Mutex},
};

use agent_plugin_http::RequestDirectory;
use axum::{
    Router,
    body::Body,
    extract::Request,
    http::{StatusCode, header},
    response::Response,
};
use codeagent_plugin_memory_management::memory_stats::{MemoryStatsConfig, MemoryStatsStore};
use codeagent_plugin_memory_management::memory_workspace::{
    HTTP_ROUTES, MemoryEventEmitter, MemorySettings, MemoryWorkspace, MemoryWorkspaceConfig,
};
use configuration_and_feature_flags_contracts::services::SettingsProvider;
use configuration_and_feature_flags_contracts::settings::{ConfigSource, LayerStatus};
use context_management_contracts::memory::{
    FindRelevantMemoriesOptions, MemoryDeletePayload, MemoryFirstRecallPayload, MemoryIndex,
    MemoryIndexApi, MemoryIndexService, MemoryRecallPayload, MemoryStatsService,
};
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Runtime, ServiceVisibility};
use core_runtime_services::http_server::{HttpServerService, RequestPrincipal};
use tempfile::TempDir;
use tower::ServiceExt;

struct EmptyIndex;
impl MemoryIndexApi for EmptyIndex {
    fn register_index(
        &self,
        _: Arc<dyn MemoryIndex>,
    ) -> Result<(), context_management_contracts::memory::MemoryError> {
        Ok(())
    }
    fn unregister_index(
        &self,
        _: &Arc<dyn MemoryIndex>,
    ) -> Result<(), context_management_contracts::memory::MemoryError> {
        Ok(())
    }
    fn find_relevant(
        &self,
        _: &str,
        _: &str,
        _: &FindRelevantMemoriesOptions,
    ) -> Result<
        Vec<context_management_contracts::memory::RelevantMemory>,
        context_management_contracts::memory::MemoryError,
    > {
        Ok(Vec::new())
    }
}

#[derive(Default)]
struct RecordingEmitter {
    deletes: Mutex<Vec<MemoryDeletePayload>>,
}
impl MemoryEventEmitter for RecordingEmitter {
    fn emit_delete(&self, payload: MemoryDeletePayload) {
        self.deletes.lock().unwrap().push(payload);
    }
    fn emit_recall(&self, _: MemoryRecallPayload) {}
    fn emit_first_recall(&self, _: MemoryFirstRecallPayload) {}
}

struct TestWorkspacePlugin {
    workspace: Arc<MemoryWorkspace>,
    settings_provider: Option<Arc<SettingsProvider>>,
}

impl Plugin for TestWorkspacePlugin {
    type Config = ();
    type Input = ();
    type PrepareError = std::convert::Infallible;
    type ApplyError = std::io::Error;
    fn name(&self) -> &str {
        "test.memory-workspace-provider"
    }
    fn prepare(&self, (): ()) -> Result<(), Self::PrepareError> {
        Ok(())
    }
    fn inject(&self, (): &()) -> InjectSpec {
        InjectSpec::none().require::<HttpServerService>()
    }
    async fn apply(&self, context: PluginRunContext, (): &()) -> Result<(), Self::ApplyError> {
        context
            .provide(Arc::new(MemoryWorkspaceService::new(Box::new(
                (*self.workspace).clone(),
            ))))
            .map_err(std::io::Error::other)?;
        let http = context
            .service_snapshot::<HttpServerService>()
            .map_err(std::io::Error::other)?;
        let registrar = http
            .registrar_for(&context)
            .map_err(std::io::Error::other)?;
        codeagent_plugin_memory_management::memory_workspace::http::register(
            &context,
            &registrar,
            Arc::clone(&self.workspace),
            self.settings_provider.clone(),
        )
    }
}

use context_management_contracts::memory::MemoryWorkspaceService;

struct Fixture {
    _root: TempDir,
    home: PathBuf,
    base: PathBuf,
    auto_mem: PathBuf,
    project: PathBuf,
}

async fn setup() -> (Runtime, Router, Fixture, Arc<RecordingEmitter>) {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let base = root.path().join("base");
    let auto_mem = root.path().join("auto-memory");
    let project = root.path().join("project");
    for directory in [&home, &base, &auto_mem, &project] {
        fs::create_dir_all(directory).unwrap();
    }
    fs::write(
        auto_mem.join("topic.md"),
        "---\ntype: project\ndescription: Topic desc\n---\nbody\n",
    )
    .unwrap();
    fs::write(project.join("AGENTS.md"), "# project\n").unwrap();
    fs::write(
        auto_mem.join("_recallStats.json"),
        serde_json::json!({"topic.md": {"recall_count": 2, "last_accessed_at_ms": 10}}).to_string(),
    )
    .unwrap();
    let emitter = Arc::new(RecordingEmitter::default());
    let config = MemoryWorkspaceConfig {
        home_dir: Some(home.clone()),
        memory_base: Some(base.clone()),
        remote_memory_base: false,
        auto_memory_dir: Some(auto_mem.clone()),
        managed_dir: None,
        additional_directories: Vec::new(),
        additional_assets_dir: None,
        include_external: false,
        settings: MemorySettings::default(),
    };
    let index = Arc::new(MemoryIndexService::new(Box::new(EmptyIndex)));
    let stats = Arc::new(MemoryStatsService::new(Box::new(MemoryStatsStore::new(
        MemoryStatsConfig::default(),
    ))));
    let workspace = Arc::new(
        MemoryWorkspace::new(config)
            .with_services(index, stats)
            .with_event_emitter(Arc::clone(&emitter) as Arc<dyn MemoryEventEmitter>),
    );
    let (runtime, router) = mount_router(Arc::clone(&workspace), None).await;
    (
        runtime,
        router,
        Fixture {
            _root: root,
            home,
            base,
            auto_mem,
            project,
        },
        emitter,
    )
}

async fn mount_router(
    workspace: Arc<MemoryWorkspace>,
    settings_provider: Option<Arc<SettingsProvider>>,
) -> (Runtime, Router) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let http = context
        .plugin(
            codeagent_plugin_http_server::HttpServerPlugin::bind("127.0.0.1:0".parse().unwrap())
                .unwrap(),
            (),
        )
        .await
        .unwrap();
    http.ready().await.unwrap();
    let provider = context
        .plugin(
            TestWorkspacePlugin {
                workspace,
                settings_provider,
            },
            (),
        )
        .await
        .unwrap();
    provider.ready().await.unwrap();
    let router = context
        .reflect()
        .get::<HttpServerService>(ServiceVisibility::Published)
        .unwrap()
        .unwrap()
        .0
        .clone()
        .with_plugin_routes(Router::new());
    (runtime, router)
}

async fn call(
    router: &Router,
    method: &str,
    uri: &str,
    principal: Option<RequestPrincipal>,
    body: Option<serde_json::Value>,
) -> (StatusCode, serde_json::Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json")
        .body(body.map_or_else(Body::empty, |value| Body::from(value.to_string())))
        .unwrap();
    if let Some(principal) = principal {
        request.extensions_mut().insert(principal);
    }
    RequestDirectory::insert(request.extensions_mut(), std::env::current_dir().ok(), None);
    let response: Response = router.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json = if bytes.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null)
    };
    (status, json)
}

fn path_query(path: &std::path::Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// SDV for GET/DELETE /api/v2/memory/files behavior.
/// # Brief
/// Verifies 401 without principal, 200 page shape with 7-value type and recallCount,
/// 400/404 errors, delete whitelist 403, missing 404, success 200 + event + stats cleanup.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sdv_memory_files_http_routes() {
    assert_eq!(HTTP_ROUTES.len(), 2);
    assert!(
        HTTP_ROUTES
            .iter()
            .any(|route| route.path == "/api/v2/memory/files" && route.method.as_str() == "GET")
    );
    assert!(
        HTTP_ROUTES
            .iter()
            .any(|route| route.path == "/api/v2/memory/files" && route.method.as_str() == "DELETE")
    );

    let (_runtime, router, fixture, emitter) = setup().await;
    let directory = path_query(&fixture.project);
    let principal = RequestPrincipal::Launcher;
    let uri = format!("/api/v2/memory/files?directory={directory}&limit=1&offset=0");
    let (status, body) = call(&router, "GET", &uri, None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    let (status, body) = call(&router, "GET", &uri, Some(principal.clone()), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["offset"], 0);
    assert_eq!(body["limit"], 1);
    assert_eq!(body["hasMore"], body["total"].as_i64().unwrap() > 1);
    let files = body["files"].as_array().unwrap();
    assert_eq!(files.len(), 1);
    let (status, all_body) = call(
        &router,
        "GET",
        &format!("/api/v2/memory/files?directory={directory}&limit=10"),
        Some(principal.clone()),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{all_body}");
    let all_files = all_body["files"].as_array().unwrap();
    let auto = all_files
        .iter()
        .find(|file| file["type"] == "AutoMem")
        .expect("AutoMem file visible");
    assert_eq!(auto["recallCount"].as_f64(), Some(2.0));
    assert!(auto["path"].as_str().unwrap().ends_with("topic.md"));
    assert_eq!(all_body["limit"], 10);

    let (status, _) = call(
        &router,
        "GET",
        &format!("/api/v2/memory/files?directory={directory}&limit=501"),
        Some(principal.clone()),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = call(
        &router,
        "GET",
        "/api/v2/memory/files",
        Some(principal.clone()),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = call(
        &router,
        "GET",
        "/api/v2/memory/files?directory=/definitely/not/here",
        Some(principal.clone()),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let forbidden_path = fixture.project.join("AGENTS.md");
    let (status, body) = call(
        &router,
        "DELETE",
        &format!("/api/v2/memory/files?directory={directory}"),
        Some(principal.clone()),
        Some(serde_json::json!({ "path": forbidden_path })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(forbidden_path.exists());

    let missing_path = fixture.auto_mem.join("missing.md");
    let (status, _) = call(
        &router,
        "DELETE",
        &format!("/api/v2/memory/files?directory={directory}"),
        Some(principal.clone()),
        Some(serde_json::json!({ "path": missing_path })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let target = fixture.auto_mem.join("topic.md");
    let (status, body) = call(
        &router,
        "DELETE",
        &format!("/api/v2/memory/files?directory={directory}"),
        Some(principal),
        Some(serde_json::json!({ "path": target })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], true);
    assert!(body["path"].as_str().unwrap().ends_with("topic.md"));
    assert!(!target.exists());
    let deletes = emitter.deletes.lock().unwrap();
    assert_eq!(deletes.len(), 1);
    assert_eq!(deletes[0].filename, "topic.md");
    let stats = codeagent_plugin_memory_management::memory_stats::read_memory_stats(
        fixture.auto_mem.to_str().unwrap(),
    )
    .unwrap();
    assert!(stats.is_empty());
    let _ = (fixture.home, fixture.base);
}

/// SDV for per-directory settings at the HTTP request boundary.
/// # Brief
/// Two request directories resolve different autoMemoryDirectory settings and
/// never share or overwrite each other's settings snapshot.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sdv_http_memory_files_are_isolated_by_request_directory_settings() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let base = root.path().join("base");
    let dir_a = root.path().join("project-a");
    let dir_b = root.path().join("project-b");
    let mem_a = root.path().join("mem-a");
    let mem_b = root.path().join("mem-b");
    for directory in [&home, &base, &dir_a, &dir_b, &mem_a, &mem_b] {
        fs::create_dir_all(directory).unwrap();
    }
    for (directory, name) in [(&mem_a, "a_only.md"), (&mem_b, "b_only.md")] {
        fs::write(
            directory.join(name),
            format!("---\ntype: project\ndescription: {name}\n---\nbody\n"),
        )
        .unwrap();
    }
    let layers = || {
        vec![
            support::layer(ConfigSource::User, LayerStatus::Included),
            support::layer(ConfigSource::Additional, LayerStatus::Included),
            support::layer(ConfigSource::Project, LayerStatus::Included),
            support::layer(ConfigSource::Local, LayerStatus::Included),
        ]
    };
    let provider = support::FakeSettingsBackend::new()
        .with_view(
            &dir_a,
            support::effective_view(
                support::settings_document(true, Some(&mem_a), &[]),
                layers(),
            ),
        )
        .with_view(
            &dir_b,
            support::effective_view(
                support::settings_document(true, Some(&mem_b), &[]),
                layers(),
            ),
        )
        .provider();
    let workspace = Arc::new(MemoryWorkspace::new(MemoryWorkspaceConfig {
        home_dir: Some(home),
        memory_base: Some(base),
        remote_memory_base: false,
        auto_memory_dir: None,
        managed_dir: None,
        additional_directories: Vec::new(),
        additional_assets_dir: None,
        include_external: false,
        settings: MemorySettings::default(),
    }));
    let (_runtime, router) = mount_router(workspace, Some(Arc::new(provider))).await;
    let principal = RequestPrincipal::Launcher;
    for (request_dir, included, excluded) in [
        (&dir_a, "a_only.md", "b_only.md"),
        (&dir_b, "b_only.md", "a_only.md"),
    ] {
        let query = path_query(request_dir);
        let (status, body) = call(
            &router,
            "GET",
            &format!("/api/v2/memory/files?directory={query}"),
            Some(principal.clone()),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let files = body["files"].as_array().unwrap();
        assert!(
            files
                .iter()
                .any(|file| file["path"].as_str().unwrap().ends_with(included)),
            "{body}"
        );
        assert!(
            !files
                .iter()
                .any(|file| file["path"].as_str().unwrap().ends_with(excluded)),
            "{body}"
        );
    }
}
