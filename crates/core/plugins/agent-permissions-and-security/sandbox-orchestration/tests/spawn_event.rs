//! 业务插件对“创建进程”事件的回答：进沙箱的命令交给沙箱启动，不进沙箱
//! 的命令让命令工具照常启动。
pub mod support;

use cordis_plugin_sdk::Runtime;
use shell_contracts::{ShellSandboxReturn, ShellSpawnOutput};
use std::sync::Arc;
use support::*;

/// 挂载权限插件的目录查询、一个沙箱运行时和业务插件。
async fn mounted(runtime: Arc<FakeRuntime>, max_in_flight: usize) -> Runtime {
    let host = mount().await;
    let root = host.context();
    mount_scope(&root).await;
    mount_runtime_service(&root, runtime).await;
    mount_orchestration(&host, max_in_flight).await;
    host
}

#[tokio::test]
async fn a_foreground_command_is_started_in_the_sandbox() {
    let fake = FakeRuntime::available();
    let host = mounted(Arc::clone(&fake), 4).await;
    let answer = offer(&host.context(), spawn("echo hi", false)).await;
    let ShellSandboxReturn::Handle(process) = answer.answer.unwrap() else {
        panic!("the command was not given to the sandbox");
    };
    assert!(!answer.local, "nothing is started locally");
    assert_eq!(fake.runs(), 1);
    assert_eq!(stdout_of(process.as_ref()).await, "sandbox:echo hi");
}

#[tokio::test]
async fn the_sandbox_receives_the_session_directories_and_the_command_limits() {
    let fake = FakeRuntime::available();
    let host = mounted(Arc::clone(&fake), 4).await;
    offer(&host.context(), spawn("echo hi", false)).await.answer.unwrap();
    let request = fake.last_request.lock().unwrap().clone().expect("a run was requested");
    assert_eq!(
        request.restrictions.filesystem.read_write,
        vec![extra(), work()]
    );
    assert_eq!(request.restrictions.filesystem.read_only, vec![notes()]);
    // 没有配置沙箱规则时网络不受限制。
    assert!(!request.restrictions.network.blocked && request.restrictions.network.allowed_hosts.is_empty());
    // 解释器、参数、工作目录、环境变量和时限都来自命令工具的请求。
    let argv: Vec<String> = request.argv.iter().map(|value| value.to_string_lossy().into_owned()).collect();
    assert!(argv[0].ends_with("bash"));
    assert_eq!(argv[5], "echo hi");
    assert_eq!(request.cwd, work());
    assert_eq!(request.env.len(), 1);
    assert_eq!(request.timeout, Some(std::time::Duration::from_secs(5)));
    assert!(!request.background);
}

#[tokio::test]
async fn a_background_command_is_started_in_the_sandbox_and_writes_the_task_file() {
    let fake = FakeRuntime::available();
    let host = mounted(Arc::clone(&fake), 4).await;
    let request = spawn("sleep 10", true);
    let ShellSpawnOutput::File { path } = &request.output.clone() else {
        unreachable!("the request writes a file");
    };
    let _ = std::fs::remove_file(path);
    let answer = offer(&host.context(), request).await;
    let ShellSandboxReturn::Handle(process) = answer.answer.unwrap() else {
        panic!("the background command was not given to the sandbox");
    };
    assert!(!answer.local, "nothing is started locally");
    // 后台命令没有时限，任务登记处通过终止来结束它。
    assert_eq!(fake.last_request.lock().unwrap().as_ref().unwrap().timeout, None);
    assert!(fake.last_request.lock().unwrap().as_ref().unwrap().background);
    process.wait().await.unwrap();
    assert_eq!(std::fs::read_to_string(path).unwrap(), "sandbox:sleep 10");
    std::fs::remove_file(path).unwrap();
}

#[tokio::test]
async fn without_a_sandbox_the_command_tool_may_start_the_command_locally() {
    let fake = FakeRuntime::unavailable();
    let host = mounted(Arc::clone(&fake), 4).await;
    let answer = offer(&host.context(), spawn("echo hi", false)).await;
    // 沙箱不可用，并且配置允许：业务插件报告失败并允许改在本地启动。
    assert!(matches!(
        answer.answer,
        Ok(ShellSandboxReturn::Failure { fallback: true, .. })
    ));
    assert!(!answer.local, "业务插件不自己启动，是否在本地启动由命令工具决定");
    assert_eq!(fake.runs(), 0);
}

#[tokio::test]
async fn a_cancelled_command_is_left_to_the_command_tool() {
    let fake = FakeRuntime::available();
    let host = mounted(Arc::clone(&fake), 4).await;
    let request = spawn("echo hi", false);
    request.cancellation.cancel();
    let answer = offer(&host.context(), request).await;
    assert!(answer.local, "a cancelled command goes back to the command tool");
    assert!(answer.answer.is_err(), "the local start reports the cancellation");
    assert_eq!(fake.assessments(), 0);
}

#[tokio::test]
async fn a_command_without_a_session_is_not_started_and_not_moved_to_the_local_host() {
    let fake = FakeRuntime::available();
    let host = mounted(Arc::clone(&fake), 4).await;
    let mut request = spawn("echo hi", false);
    request.origin.session_id = None;
    let answer = offer(&host.context(), request).await;
    assert!(matches!(
        answer.answer,
        Ok(ShellSandboxReturn::Failure { fallback: false, detail })
            if detail == "the call has no session, so its directories are unknown"
    ));
    assert!(!answer.local);
    assert_eq!(fake.runs(), 0);
}

#[tokio::test]
async fn one_command_more_than_the_limit_is_refused_and_never_moved_to_the_local_host() {
    let fake = FakeRuntime::available();
    let host = mounted(Arc::clone(&fake), 1).await;
    // 第一条前台命令在沙箱里运行，结束前一直占着名额。
    let ShellSandboxReturn::Handle(running) = offer(&host.context(), spawn("sleep 10", false))
        .await
        .answer
        .unwrap()
    else {
        unreachable!("the first command is confined");
    };
    let answer = offer(&host.context(), spawn("echo second", false)).await;
    assert!(matches!(
        answer.answer,
        Ok(ShellSandboxReturn::Failure { fallback: false, .. })
    ));
    assert!(!answer.local);
    assert_eq!(fake.runs(), 1);
    // 命令结束后名额空出来。
    running.wait().await.unwrap();
    drop(running);
    assert!(matches!(
        offer(&host.context(), spawn("echo third", false)).await.answer,
        Ok(ShellSandboxReturn::Handle(_))
    ));
}

#[tokio::test]
async fn without_the_sandbox_services_the_plugin_leaves_every_command_to_the_command_tool() {
    let fake = FakeRuntime::available();
    let host = mount().await;
    // 没有权限插件的目录查询：业务插件不接管任何命令。
    mount_runtime_service(&host.context(), Arc::clone(&fake)).await;
    mount_orchestration(&host, 4).await;
    let answer = offer(&host.context(), spawn("echo hi", false)).await;
    assert!(answer.local);
    assert_eq!(fake.assessments(), 0);
}