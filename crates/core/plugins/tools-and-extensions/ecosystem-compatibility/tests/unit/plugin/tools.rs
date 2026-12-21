use super::*;
use codeagent_compatibility_plugin_host_manager::PluginLoadRequest;
use codeagent_plugin_observability_service::{OperationRecordLimits, OperationRecordsHost};
use codeagent_plugin_tool_runtime::{
    ToolRuntimeHost, ToolRuntimeLimits, ToolRuntimeProviderPlugin,
};
use cordis_plugin_sdk::{PreparedPlugin, Runtime, ServiceVisibility, sdk::PropertyContextExt};
use core_contracts::{AgentId, SessionId};
use std::{collections::BTreeSet, num::NonZeroUsize, time::Duration};
use tool_execution_contracts::{ToolAccessPolicy, ToolAuthority, ToolSchemaQuery, ToolSourceId};

#[test]
fn extension_tool_result_keeps_metadata() {
    let body = produced(ToolExecuteResponse {
        output: "done".to_owned(),
        is_error: false,
        metadata: Some(
            [
                ("rows".to_owned(), serde_json::json!(2)),
                ("truncated".to_owned(), serde_json::json!(false)),
            ]
            .into_iter()
            .collect(),
        ),
    });
    let ToolBodyOutput::Produced(raw) = body else {
        panic!("extension tool must produce a raw output");
    };
    assert_eq!(raw.value()["metadata"]["rows"], serde_json::json!(2));

    let result = output_descriptor()(&raw).unwrap();
    assert_eq!(result.content, "done");
    assert!(!result.is_error);
    assert_eq!(
        result.structured,
        Some(serde_json::json!({"rows": 2, "truncated": false}))
    );
}

#[tokio::test]
async fn retire_tools_removes_registered_custom_tools() {
    let authority = Arc::new(ToolAuthority::new());
    let recorder = OperationRecordsHost::new(OperationRecordLimits {
        max_operations: NonZeroUsize::new(16).unwrap(),
        max_active: NonZeroUsize::new(8).unwrap(),
        max_marks: NonZeroUsize::new(4).unwrap(),
        max_query: NonZeroUsize::new(16).unwrap(),
        max_storage_bytes: NonZeroUsize::new(1024 * 1024).unwrap(),
    })
    .unwrap()
    .recorder();
    let host = Arc::new(
        ToolRuntimeHost::new(
            Arc::clone(&authority),
            ToolRuntimeLimits {
                max_json_depth: NonZeroUsize::new(32).unwrap(),
                cancellation_poll: Duration::from_millis(2),
                progress_interval: Duration::from_millis(20),
                governance_timeout: Some(Duration::from_secs(2)),
            },
            tokio::runtime::Handle::current(),
            recorder,
        )
        .unwrap(),
    );
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    root.spawn(PreparedPlugin::prepare(ToolRuntimeProviderPlugin, host).unwrap())
        .await
        .unwrap();
    let service = root
        .reflect()
        .get::<ToolRuntimeService>(ServiceVisibility::Published)
        .ok()
        .flatten()
        .unwrap();

    let caller = authority
        .caller(
            AgentId::from("agent".to_owned()),
            SessionId::from("session".to_owned()),
            Vec::new(),
        )
        .unwrap();
    let access =
        ToolAccessPolicy::new(caller, authority.root_scope(), None, BTreeSet::new()).unwrap();
    let definition = ToolDefinition::new(
        ToolName::new("cleanup-target").unwrap(),
        "cleanup target".to_owned(),
        serde_json::json!({"type":"object"}),
        Vec::new(),
        None,
        Arc::new(|_| {
            Box::pin(async move {
                Ok(ToolBodyOutput::Produced(ToolRawOutput::new(
                    serde_json::json!({"output":"ok","isError":false}),
                )))
            })
        }),
        output_descriptor(),
    )
    .unwrap();
    let registration = service
        .register(
            &authority.root_scope(),
            definition,
            ToolRegistrationOptions::new(
                ToolRegistrationOwner::new(),
                ToolSourceId::new("test/source").unwrap(),
            ),
        )
        .unwrap();

    let before = service
        .schemas(&ToolSchemaQuery::new(access.clone()))
        .unwrap();
    assert!(
        before
            .schemas()
            .iter()
            .any(|schema| schema.name.as_str() == "cleanup-target")
    );

    retire_tools(&service, &[registration]).await;

    let after = service.schemas(&ToolSchemaQuery::new(access)).unwrap();
    assert!(
        !after
            .schemas()
            .iter()
            .any(|schema| schema.name.as_str() == "cleanup-target")
    );
}

#[tokio::test]
async fn same_tool_name_in_two_plugins_does_not_collide() {
    let authority = Arc::new(ToolAuthority::new());
    let recorder = OperationRecordsHost::new(OperationRecordLimits {
        max_operations: NonZeroUsize::new(16).unwrap(),
        max_active: NonZeroUsize::new(8).unwrap(),
        max_marks: NonZeroUsize::new(4).unwrap(),
        max_query: NonZeroUsize::new(16).unwrap(),
        max_storage_bytes: NonZeroUsize::new(1024 * 1024).unwrap(),
    })
    .unwrap()
    .recorder();
    let host = Arc::new(
        ToolRuntimeHost::new(
            Arc::clone(&authority),
            ToolRuntimeLimits::default(),
            tokio::runtime::Handle::current(),
            recorder,
        )
        .unwrap(),
    );
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    root.spawn(PreparedPlugin::prepare(ToolRuntimeProviderPlugin, host).unwrap())
        .await
        .unwrap();
    let service = root
        .reflect()
        .get::<ToolRuntimeService>(ServiceVisibility::Published)
        .ok()
        .flatten()
        .unwrap();
    let scope = authority.root_scope();
    let mut policy = codeagent_compatibility_plugin_host_manager::SidecarPolicy::new(
        "node",
        "unit",
        "workspace",
    );
    policy.idle_exit = None;
    let bridge = SidecarBridge::new(
        policy,
        Arc::new(
            codeagent_compatibility_plugin_host_manager::UnitProcessTransport::new("node", "unit"),
        ),
    );
    let declaration = |plugin_id: &str| PluginTool {
        plugin_id: plugin_id.to_owned(),
        tool: codeagent_compatibility_plugin_host_manager::ToolDeclaration {
            name: "lookup".to_owned(),
            description: "Look something up".to_owned(),
            parameters: serde_json::from_value(serde_json::json!({"type": "object"})).unwrap(),
        },
    };

    let installed = ExtensionTools::install(
        &bridge,
        &service,
        &scope,
        "workspace",
        vec![
            declaration("plugin-extension:demo@team:1.0.0:user:a:extensions/a.ts"),
            // 同一插件的另一个脚本声明同名工具：用脚本文件名词干区分。
            declaration("plugin-extension:demo@team:1.0.0:user:b:extensions/b.ts"),
            declaration("plugin-extension:other@team:1.0.0:user:b:extensions/a.ts"),
            declaration("legacy"),
        ],
    )
    .await;

    let names: BTreeSet<_> = installed
        .registrations
        .iter()
        .map(|registration| registration.name().as_str().to_owned())
        .collect();
    assert_eq!(names.len(), 4, "{names:?}");
    assert!(names.contains("plugin.demo.a.lookup"), "{names:?}");
    assert!(names.contains("plugin.demo.b.lookup"), "{names:?}");
    assert!(names.contains("plugin.other.a.lookup"), "{names:?}");
    assert!(names.contains("lookup"), "{names:?}");
    installed.shutdown().await;
}

#[test]
fn extension_file_stem_sanitizes_invalid_characters() {
    assert_eq!(
        extension_file_stem("plugin-extension:demo@team:1.0.0:user:a:extensions/my tool.ts"),
        Some("my-tool".to_owned())
    );
    assert_eq!(
        extension_file_stem("plugin-extension:demo@team:1.0.0:user:a:extensions/a.ts"),
        Some("a".to_owned())
    );
}

#[tokio::test]
async fn user_tool_falls_back_to_plugin_root() {
    let mut policy = codeagent_compatibility_plugin_host_manager::SidecarPolicy::new(
        "node",
        "unit",
        "workspace",
    );
    policy.idle_exit = None;
    let bridge = SidecarBridge::new(
        policy,
        Arc::new(
            codeagent_compatibility_plugin_host_manager::UnitProcessTransport::new("node", "unit"),
        ),
    );
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("demo");
    std::fs::create_dir_all(root.join("extensions")).unwrap();
    let entry = root.join("extensions/a.ts");
    std::fs::write(&entry, "export {}\n").unwrap();
    let plugin_id = "plugin-extension:demo@team:1.0.0:user:abc:extensions/a.ts";
    bridge
        .register_plugin_extension(
            PluginLoadRequest {
                plugin_id: plugin_id.to_owned(),
                ecosystem: "codeagent".to_owned(),
                entry: entry.to_string_lossy().into_owned(),
                directory: root.to_string_lossy().into_owned(),
                worktree: root.to_string_lossy().into_owned(),
                scope: "user".to_owned(),
                source_digest: None,
                init: Default::default(),
                grants: Vec::new(),
            },
            codeagent_compatibility_plugin_host_manager::ExtensionPolicy {
                project: None,
                root: root.clone(),
            },
        )
        .await
        .unwrap();

    // 会话 cwd 未知：用户级扩展回退到插件安装根目录。
    assert_eq!(
        tool_directory(&bridge, plugin_id, "unknown", "workspace"),
        root.to_string_lossy()
    );
    // 会话 cwd 已知：使用会话目录。
    let session = directory.path().join("session");
    std::fs::create_dir_all(&session).unwrap();
    bridge.record_session_cwd("s-1", &session);
    assert_eq!(
        tool_directory(&bridge, plugin_id, "s-1", "workspace"),
        std::fs::canonicalize(&session)
            .unwrap()
            .to_string_lossy()
            .trim_start_matches(r"\\?\")
    );
    // 旧扩展保持固定 workspace。
    assert_eq!(
        tool_directory(&bridge, "legacy", "s-1", "workspace"),
        "workspace"
    );
}
