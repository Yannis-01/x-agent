//! 通过真实运行时装载插件，检验两工具注册、退役注销与 disabled 门控。

use codeagent_plugin_tool_deferred_discovery::{DeferredToolsConfig, DeferredToolsPlugin};
use codeagent_plugin_tool_runtime::{
    ToolRuntimeHost, ToolRuntimeLimits, ToolRuntimeProviderPlugin,
};
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{PreparedPlugin, Runtime, ServiceVisibility};
use observability_service_contracts::OperationRecorder;
use std::{num::NonZeroUsize, sync::Arc, time::Duration};
use tool_execution_contracts::ToolRuntimeService;
use tool_execution_contracts::{ToolAuthority, ToolCatalog, ToolSchemaQuery};

fn limits() -> ToolRuntimeLimits {
    ToolRuntimeLimits {
        max_json_depth: NonZeroUsize::new(32).unwrap(),
        cancellation_poll: Duration::from_millis(2),
        progress_interval: Duration::from_millis(20),
        governance_timeout: Some(Duration::from_secs(2)),
    }
}

async fn runtime() -> (Runtime, Arc<ToolAuthority>, Arc<ToolRuntimeService>) {
    let authority = Arc::new(ToolAuthority::new());
    let host = Arc::new(
        ToolRuntimeHost::new(
            Arc::clone(&authority),
            limits(),
            tokio::runtime::Handle::current(),
            fixture_recorder(),
        )
        .unwrap(),
    );
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    runtime
        .context()
        .spawn(PreparedPlugin::prepare(ToolRuntimeProviderPlugin, host).unwrap())
        .await
        .unwrap();
    let service = runtime
        .context()
        .reflect()
        .get::<ToolRuntimeService>(ServiceVisibility::Published)
        .ok()
        .flatten()
        .unwrap();
    (runtime, authority, service)
}

fn fixture_recorder() -> OperationRecorder {
    use codeagent_plugin_observability_service::{OperationRecordLimits, OperationRecordsHost};
    static HOST: std::sync::OnceLock<OperationRecordsHost> = std::sync::OnceLock::new();
    HOST.get_or_init(|| {
        let n = |v| NonZeroUsize::new(v).unwrap();
        OperationRecordsHost::new(OperationRecordLimits {
            max_operations: n(256),
            max_active: n(128),
            max_marks: n(32),
            max_query: n(256),
            max_storage_bytes: n(4 * 1024 * 1024),
        })
        .unwrap()
    })
    .recorder()
}

fn visible(service: &ToolRuntimeService, authority: &ToolAuthority) -> Vec<String> {
    let policy = tool_execution_contracts::ToolAccessPolicy::new(
        authority
            .caller("agent".into(), "session".into(), vec![])
            .unwrap(),
        authority.root_scope(),
        None,
        Default::default(),
    )
    .unwrap();
    service
        .schemas(&ToolSchemaQuery::new(policy))
        .unwrap()
        .into_infos()
        .into_iter()
        .map(|info| info.schema.name.to_string())
        .collect()
}

#[tokio::test]
async fn the_plugin_registers_both_tools_and_retirement_removes_them() {
    let (runtime, authority, service) = runtime().await;
    let fiber = runtime
        .context()
        .plugin(
            DeferredToolsPlugin,
            DeferredToolsConfig::from_authority(&authority),
        )
        .await
        .unwrap();
    let names = visible(&service, &authority);
    assert!(names.contains(&"ToolSearch".to_owned()));
    assert!(names.contains(&"ExecuteTool".to_owned()));

    fiber.dispose().await.unwrap();
    assert!(
        !visible(&service, &authority)
            .iter()
            .any(|name| name == "ToolSearch" || name == "ExecuteTool"),
        "retirement unregisters both tools"
    );
}

#[tokio::test]
async fn a_disabled_plugin_registers_neither_tool() {
    let (runtime, authority, service) = runtime().await;
    let mut config = DeferredToolsConfig::from_authority(&authority);
    config.enabled = false;
    runtime
        .context()
        .plugin(DeferredToolsPlugin, config)
        .await
        .unwrap();
    let names = visible(&service, &authority);
    assert!(!names.iter().any(|name| name == "ToolSearch"));
    assert!(!names.iter().any(|name| name == "ExecuteTool"));
}
