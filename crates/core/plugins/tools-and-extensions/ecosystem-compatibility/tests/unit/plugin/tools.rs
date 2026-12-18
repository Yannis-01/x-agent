use super::*;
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
