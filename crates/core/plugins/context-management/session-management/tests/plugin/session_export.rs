//! `session-export` 插件的生命周期：有 HTTP 服务时只注册 v2 导出端点，没有 HTTP 服务时照常启动，
//! 必需的 transcript / session 服务缺席时保持等待。

use super::support;
use agent_plugin_http::Method;
use codeagent_plugin_session_management::ContextServiceSnapshot;
use codeagent_plugin_session_management::codeagent::session_meta::SessionMetaConfig;
use codeagent_plugin_session_management::codeagent::transcript::Transcript;
use codeagent_plugin_session_management::codeagent::transcript_jsonl::{
    JsonlStore, JsonlStoreConfig, SharedJsonlStore,
};
use codeagent_plugin_session_management::plugin::codeagent::session::SessionPlugin;
use codeagent_plugin_session_management::plugin::codeagent::session_export::SessionExportPlugin;
use codeagent_plugin_session_management::plugin::codeagent::session_meta::SessionMetaPlugin;
use context_management_contracts::transcript::service::TranscriptService;
use cordis_plugin_sdk::{Context, FiberHandle, FiberState};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

const EXPORT_ROUTE: (Method, &str) = (Method::POST, "/api/v2/session/{session_id}/export");

/// 挂载导出插件依赖的真实栈（transcript + JSONL 后端 + session-meta + session）；`http` 为
/// `Some` 时先挂记录路由的假 HTTP 服务。返回全部 fiber，调用方须持有到测试结束。
async fn mount_stack(
    root: &Context,
    root_dir: &Path,
    http: Option<support::http::RecordedRoutes>,
) -> Vec<FiberHandle> {
    let mut fibers = Vec::new();
    if let Some(routes) = http {
        fibers.push(
            root.plugin(support::http::FakeHttpPlugin { routes }, ())
                .await
                .unwrap(),
        );
    }
    fibers.push(root.plugin(Transcript::new(), ()).await.unwrap());
    let store = Arc::new(JsonlStore::with_test_write_settings(
        JsonlStoreConfig::new(root_dir.join("home")),
        Duration::ZERO,
        100_usize * 1024_usize * 1024_usize,
    ));
    let shared = SharedJsonlStore::new(Arc::clone(&store));
    root.service_snapshot::<TranscriptService>()
        .unwrap()
        .api
        .register_store(Box::new(shared))
        .expect("a fresh transcript accepts its first backend");
    fibers.push(
        root.plugin(
            SessionMetaPlugin,
            SessionMetaConfig {
                db_path: Some(root_dir.join("session_meta.db")),
                ..Default::default()
            },
        )
        .await
        .unwrap(),
    );
    fibers.push(
        root.plugin(SessionPlugin::default(), support::test_config(root_dir))
            .await
            .unwrap(),
    );
    fibers.push(root.plugin(SessionExportPlugin, ()).await.unwrap());
    fibers
}

#[tokio::test]
async fn session_export_plugin_registers_the_v2_route_when_http_is_available() {
    let (runtime, root) = support::runtime();
    let dir = tempfile::tempdir().unwrap();
    let routes = support::http::RecordedRoutes::default();
    let fibers = mount_stack(&root, dir.path(), Some(routes.clone())).await;

    assert!(
        support::http::wait_for_routes(&routes, 9_usize).await,
        "会话端点 8 个与导出端点 1 个都应注册完"
    );
    assert!(
        routes
            .router(EXPORT_ROUTE.0.clone(), EXPORT_ROUTE.1)
            .is_some(),
        "导出插件应注册 v2 导出端点"
    );
    assert!(
        routes
            .router(Method::POST, "/api/v1/session/{session_id}/export")
            .is_none(),
        "导出端点只在 v2 提供"
    );
    assert_eq!(
        fibers.last().unwrap().ready().await.unwrap().state,
        FiberState::Active
    );
    drop(fibers);
    drop(root);
    drop(runtime);
}

#[tokio::test]
async fn session_export_plugin_starts_without_http() {
    let (runtime, root) = support::runtime();
    let dir = tempfile::tempdir().unwrap();
    let fibers = mount_stack(&root, dir.path(), None).await;

    // HTTP 服务可选：没有它时插件照常启动，只是不注册端点。
    assert_eq!(
        fibers.last().unwrap().ready().await.unwrap().state,
        FiberState::Active
    );
    drop(fibers);
    drop(root);
    drop(runtime);
}

#[tokio::test]
async fn session_export_plugin_waits_for_its_required_services() {
    let (runtime, root) = support::runtime();
    let fiber = root.plugin(SessionExportPlugin, ()).await.unwrap();

    // transcript 与 session 服务都是必需依赖：缺席时插件不启动，保持等待。
    assert_eq!(fiber.ready().await.unwrap().state, FiberState::Pending);
    drop(fiber);
    drop(root);
    drop(runtime);
}
