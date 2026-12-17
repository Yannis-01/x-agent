//! 服务端启动后，两个协同插件（subagent 与 agent_team）的六个工具已经登记到真实工具运行时：
//! 真实会话的工具阶段才能派发子代理与派生团队成员。

use core_bootstrap::LocalService;
use std::sync::Arc;
use std::time::Duration;
use tool_execution_contracts::{ToolAccessPolicy, ToolCatalog, ToolName};

/// SDV for the coordination tools registered at server startup.
/// # Brief
/// `runtime_plugins` mounts the subagent plugin right after the agent runtime and the agent team
/// plugin right after it, so the six tools must be discoverable in the real tool catalog that the
/// model-facing loop queries once the server is serving.
#[tokio::test]
async fn startup_registers_the_coordination_tools() {
    let directory = tempfile::tempdir().unwrap();
    let service = LocalService::open(
        &directory.path().canonicalize().unwrap(),
        "127.0.0.1:0".parse().unwrap(),
        "local-agent-coordination-test",
    )
    .await
    .unwrap();
    // 句柄在服务启动前就能取到；运行时的服务槽在 `serve_until` 期间发布。
    let handle = service
        .tool_runtime()
        .expect("the server mounts the tool runtime");
    let catalog = Arc::clone(&handle.service);
    let authority = Arc::clone(&handle.authority);
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let serving = tokio::spawn(async move {
        service
            .serve_until(async move {
                let _ = stopped.await;
            })
            .await
    });

    let access = ToolAccessPolicy::new(
        authority
            .caller("agent".into(), "session".into(), vec![])
            .unwrap(),
        authority.root_scope(),
        None,
        Default::default(),
    )
    .unwrap();
    let names = [
        "Agent",
        "SendMessage",
        "TeamCreate",
        "Teammate",
        "TeamMessage",
        "TeamDelete",
    ];
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    let mut missing = names.to_vec();
    while !missing.is_empty() {
        missing.retain(|name| {
            let found = catalog
                .lookup(&ToolName::new(*name).unwrap(), &access)
                .expect("the tool catalog answers");
            found.is_none()
        });
        if missing.is_empty() {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "tools are not registered after startup: {missing:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let _ = stop.send(());
    serving.await.unwrap().unwrap();
}
