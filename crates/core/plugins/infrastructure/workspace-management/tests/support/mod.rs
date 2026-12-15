//! 集成测试共用的装配：真实的基础存储与 HTTP 服务，加上固定的会话清单。

// 每个集成测试二进制只用到其中一部分装配。
#![allow(dead_code)]

use codeagent_plugin_configuration_and_feature_flags::SettingsPlugin;
use codeagent_plugin_configuration_and_feature_flags::settings::SettingsPaths;
use codeagent_plugin_storage::{StorageConfig, StoragePlugin};
use codeagent_plugin_workspace_management::{
    Activation, Factory, SessionDirectory, SessionDirectorySource, WorkspaceConfig, WorkspaceError,
    WorkspacePlugin, WorkspaceService,
};
use context_management_contracts::{BoxFuture, SessionId};
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{Runtime, ServiceRef, ServiceVisibility};
use core_runtime_services::http_server::HttpServerService;
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

/// 一份固定的会话清单，代替真实的会话服务。
#[derive(Clone, Default)]
pub struct FakeSessions {
    sessions: Arc<Mutex<Vec<(SessionId, PathBuf)>>>,
}

impl FakeSessions {
    pub fn insert(&self, session_id: &str, cwd: impl Into<PathBuf>) {
        self.sessions
            .lock()
            .expect("session list lock")
            .push((SessionId::from(session_id), cwd.into()));
    }

    pub fn remove(&self, session_id: &str) {
        self.sessions
            .lock()
            .expect("session list lock")
            .retain(|(id, _)| id.as_str() != session_id);
    }
}

impl SessionDirectorySource for FakeSessions {
    fn list_sessions(&self) -> BoxFuture<'_, Result<Vec<SessionDirectory>, WorkspaceError>> {
        Box::pin(async move {
            Ok(self
                .sessions
                .lock()
                .expect("session list lock")
                .iter()
                .map(|(session_id, cwd)| SessionDirectory {
                    session_id: session_id.clone(),
                    cwd: cwd.clone(),
                })
                .collect())
        })
    }

    fn session_exists(&self, session_id: SessionId) -> BoxFuture<'_, Result<bool, WorkspaceError>> {
        Box::pin(async move {
            Ok(self
                .sessions
                .lock()
                .expect("session list lock")
                .iter()
                .any(|(id, _)| *id == session_id))
        })
    }
}

/// 已挂载基础存储与 HTTP 服务的运行时，以及各自独立的数据目录。
pub struct Harness {
    pub runtime: Runtime,
    pub data: tempfile::TempDir,
    pub router: axum::Router,
    _http: cordis_plugin_sdk::FiberHandle,
    _storage: cordis_plugin_sdk::FiberHandle,
    _settings: cordis_plugin_sdk::FiberHandle,
}

/// 启动运行时并挂载基础存储与 HTTP 服务。
pub async fn start() -> Harness {
    start_with_global_state(None).await
}

/// 启动运行时并挂载基础存储与 HTTP 服务；`global_state` 在挂载配置模块之前写入
/// `.cac.json`，用来预置已有的全局状态。
pub async fn start_with_global_state(global_state: Option<serde_json::Value>) -> Harness {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let data = tempfile::tempdir().expect("data directory");
    if let Some(state) = global_state {
        std::fs::write(
            data.path().join(".cac.json"),
            serde_json::to_vec(&state).expect("serialize global state"),
        )
        .expect("seed global state");
    }
    let storage = context
        .plugin(StoragePlugin, StorageConfig::default())
        .await
        .expect("storage plugin");
    let http = context
        .plugin(
            codeagent_plugin_http_server::HttpServerPlugin::bind(
                "127.0.0.1:0".parse().expect("loopback address"),
            )
            .expect("reserve the loopback port"),
            (),
        )
        .await
        .expect("HTTP server plugin");
    http.ready().await.expect("HTTP server ready");
    // 信任状态经配置模块读写；它的主目录指向测试数据目录，不触碰用户主目录。
    let settings = context
        .plugin(
            SettingsPlugin,
            Some(SettingsPaths {
                home_dir: data.path().to_owned(),
                user_dir: data.path().join("user"),
                additional_dir: None,
            }),
        )
        .await
        .expect("settings plugin");
    let router = context
        .reflect()
        .get::<HttpServerService>(ServiceVisibility::Published)
        .expect("HTTP service lookup")
        .expect("HTTP service published")
        .0
        .clone()
        .with_plugin_routes(axum::Router::new());
    Harness {
        runtime,
        data,
        router,
        _http: http,
        _storage: storage,
        _settings: settings,
    }
}

impl Harness {
    /// 登记库文件位于测试数据目录下。
    pub fn database(&self) -> PathBuf {
        self.data.path().join("workspace_management.db")
    }

    /// 用固定的会话清单挂载 Workspace 插件，并等待它就绪。
    pub async fn mount(&self, sessions: Arc<FakeSessions>) -> Activation {
        let activation = Factory
            .activate(
                &self.runtime.context(),
                WorkspacePlugin,
                WorkspaceConfig {
                    database_path: self.database(),
                    session_directory_source: Some(sessions),
                },
            )
            .await
            .expect("workspace plugin");
        activation
            .fiber()
            .ready()
            .await
            .expect("workspace plugin ready");
        activation
    }
}

/// 取得当前代次发布的 Workspace 服务。
pub async fn service(harness: &Harness) -> ServiceRef<WorkspaceService> {
    harness
        .runtime
        .context()
        .get::<WorkspaceService>()
        .expect("workspace service published")
}

/// 轮询直到条件成立；超时说明后台处理没有完成。
pub async fn wait_for<F, Fut>(mut condition: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while !condition().await {
        assert!(
            tokio::time::Instant::now() < deadline,
            "condition was not met before the deadline"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// 在数据目录下新建一个目录。
pub fn directory(harness: &Harness, name: &str) -> PathBuf {
    let path = harness.data.path().join(name);
    std::fs::create_dir(&path).expect("create directory");
    path
}
