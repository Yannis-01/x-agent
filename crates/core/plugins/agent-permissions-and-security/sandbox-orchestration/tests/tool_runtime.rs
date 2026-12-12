//! 真实工具运行时下的验证：业务插件监听 `tool.execute`，进沙箱的命令由沙箱
//! 运行并把结果交还给工具，不进沙箱的命令由工具自己执行。
pub mod support;

use codeagent_plugin_sandbox_orchestration::{BASH_TOOL_NAME, POWERSHELL_TOOL_NAME};
use cordis_plugin_sdk::Runtime;
use tool_execution_contracts::{ToolAuthority, ToolCatalog, ToolOutcome};
use serde_json::json;
use std::sync::Arc;
use tool_execution_contracts::{ToolRegistrationOptions, ToolRegistrationOwner, ToolSourceId};
use support::*;

fn options() -> ToolRegistrationOptions {
    ToolRegistrationOptions::new(ToolRegistrationOwner::new(), ToolSourceId::new("test/sandbox").unwrap())
}

async fn mount(runtime: Arc<FakeRuntime>) -> (Runtime, Arc<tool_execution_contracts::ToolRuntimeService>, ToolAuthority) {
    let (runtime_host, service, authority) = mount_runtime().await;
    let root = runtime_host.context();
    mount_scope(&root).await;
    mount_runtime_service(&root, runtime).await;
    mount_orchestration(&root).await;
    for name in [BASH_TOOL_NAME, POWERSHELL_TOOL_NAME, "NotePad"] {
        service
            .register(&authority.root_scope(), tool(name), options())
            .unwrap();
    }
    (runtime_host, service, authority)
}

#[tokio::test]
async fn a_bash_command_runs_in_the_sandbox_and_its_result_reaches_the_tool() {
    let fake = FakeRuntime::available();
    let (_host, service, authority) = mount(Arc::clone(&fake)).await;
    let content = invoke(&service, call("Bash", "c1", json!({"command": "echo hi", "timeout": 1000})), call_context(&authority)).await;
    assert_eq!(content, "sandbox:echo hi");
    assert_eq!(fake.runs.load(std::sync::atomic::Ordering::Acquire), 1);
}

#[tokio::test]
async fn the_sandbox_receives_the_session_directories_and_the_command_limits() {
    let fake = FakeRuntime::available();
    let (_host, service, authority) = mount(Arc::clone(&fake)).await;
    invoke(&service, call("PowerShell", "c1", json!({"command": "Get-ChildItem", "timeout": 1000})), call_context(&authority)).await;
    let restrictions = fake.last_restrictions.lock().unwrap().clone().expect("a run was requested");
    assert_eq!(
        restrictions.filesystem.read_write,
        vec![extra(), work()]
    );
    assert_eq!(restrictions.filesystem.read_only, vec![notes()]);
    // 没有配置沙箱规则时网络不受限制。
    assert!(!restrictions.network.blocked && restrictions.network.allowed_hosts.is_empty());
    // 没有做不到的限制时什么都不去掉。
    assert!(fake.last_decision.lock().unwrap().as_ref().unwrap().dropped.is_empty());
}

#[tokio::test]
async fn without_a_sandbox_the_tool_runs_the_command_itself() {
    let fake = FakeRuntime::unavailable();
    let (_host, service, authority) = mount(Arc::clone(&fake)).await;
    let content = invoke(&service, call("Bash", "c1", json!({"command": "echo hi", "timeout": 1000})), call_context(&authority)).await;
    assert_eq!(content, "outside");
    assert_eq!(fake.runs.load(std::sync::atomic::Ordering::Acquire), 0);
}

#[tokio::test]
async fn a_command_that_ran_outside_because_no_sandbox_is_available_says_so() {
    let fake = FakeRuntime::unavailable();
    let (_host, service, authority) = mount(Arc::clone(&fake)).await;
    let result = invoke_result(
        &service,
        call("Bash", "c1", json!({"command": "echo hi", "timeout": 1000})),
        call_context(&authority),
    )
    .await;
    assert!(matches!(result.outcome(), Ok(ToolOutcome::Completed(_))));
    // 命令在沙箱外执行，结果里注明了这一点。
    assert_eq!(
        result.deferred_context(),
        vec![serde_json::json!({"sandboxed": false, "reason": "sandbox_unavailable"})]
    );
}

#[tokio::test]
async fn a_sandboxed_command_is_reported_as_sandboxed() {
    let fake = FakeRuntime::available();
    let (_host, service, authority) = mount(Arc::clone(&fake)).await;
    let result = invoke_result(
        &service,
        call("Bash", "c1", json!({"command": "echo hi", "timeout": 1000})),
        call_context(&authority),
    )
    .await;
    let context = result.deferred_context();
    assert_eq!(context.len(), 1);
    assert_eq!(context[0]["sandboxed"], true);
}

#[tokio::test]
async fn other_tools_are_not_intercepted() {
    let fake = FakeRuntime::available();
    let (_host, service, authority) = mount(Arc::clone(&fake)).await;
    let content = invoke(&service, call("NotePad", "c1", json!({})), call_context(&authority)).await;
    assert_eq!(content, "outside");
    assert_eq!(fake.assessments.load(std::sync::atomic::Ordering::Acquire), 0);
}

#[tokio::test]
async fn a_background_command_runs_outside_the_sandbox() {
    let fake = FakeRuntime::available();
    let (_host, service, authority) = mount(Arc::clone(&fake)).await;
    let content = invoke(
        &service,
        call("Bash", "c1", json!({"command": "echo hi", "timeout": 1000, "run_in_background": true})),
        call_context(&authority),
    )
    .await;
    // 后台命令不进沙箱：由命令工具自己启动，沙箱不会收到任何请求。
    assert_eq!(content, "outside");
    assert_eq!(fake.runs.load(std::sync::atomic::Ordering::Acquire), 0);
    assert_eq!(fake.assessments.load(std::sync::atomic::Ordering::Acquire), 0);
    // 这不是“沙箱不可用”，所以结果里不带说明。
    let result = invoke_result(
        &service,
        call("Bash", "c2", json!({"command": "echo hi", "run_in_background": true})),
        call_context(&authority),
    )
    .await;
    assert!(result.deferred_context().is_empty());
}

#[tokio::test]
async fn without_the_sandbox_services_the_plugin_leaves_every_command_to_the_tool() {
    let (host, service, authority) = mount_runtime().await;
    mount_orchestration(&host.context()).await;
    service
        .register(&authority.root_scope(), tool("Bash"), options())
        .unwrap();
    let content = invoke(&service, call("Bash", "c1", json!({"command": "echo hi"})), call_context(&authority)).await;
    assert_eq!(content, "outside");
}