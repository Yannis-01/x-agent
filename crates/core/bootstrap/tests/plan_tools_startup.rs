//! 服务端启动后，进入和退出 plan 模式的两个工具已经登记到工具运行时，可以被查找和调用。
use core_bootstrap::LocalService;
use tool_execution_contracts::{ToolAccessPolicy, ToolCatalog, ToolName};

/// SDV for the plan mode tools registered at server startup.
/// # Brief
/// The server passes the tool runtime's scope to the permission plugin, so EnterPlanMode and
/// ExitPlanMode are registered on the runtime when it starts.
#[tokio::test]
async fn startup_registers_the_plan_mode_tools() {
    let directory = tempfile::tempdir().unwrap();
    let service = LocalService::open(
        &directory.path().canonicalize().unwrap(),
        "127.0.0.1:0".parse().unwrap(),
        "local-plan-tools-test",
    )
    .await
    .unwrap();
    let runtime = service
        .tool_runtime()
        .expect("the server mounts the tool runtime");
    let access = ToolAccessPolicy::new(
        runtime
            .authority
            .caller("agent".into(), "session".into(), vec![])
            .unwrap(),
        runtime.authority.root_scope(),
        None,
        Default::default(),
    )
    .unwrap();
    for name in ["EnterPlanMode", "ExitPlanMode"] {
        let found = runtime
            .service
            .lookup(&ToolName::new(name).unwrap(), &access);
        assert!(found.is_ok(), "{name} is not registered: {:?}", found.err());
    }
    // 正常关闭服务。
    service.serve_until(std::future::ready(())).await.unwrap();
}
