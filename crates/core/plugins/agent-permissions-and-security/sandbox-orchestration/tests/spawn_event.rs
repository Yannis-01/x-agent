//! 业务插件对“创建进程”事件的回答：进沙箱的命令在沙箱里运行到结束，
//! 不进沙箱的命令让命令工具照常启动。
pub mod support;

use cordis_plugin_sdk::Runtime;
use codeagent_plugin_sandbox_orchestration::REFUSED_EXIT_CODE;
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
    let ShellSandboxReturn::Finished(outcome) = answer.answer.unwrap() else {
        panic!("the command was not given to the sandbox");
    };
    assert!(!answer.local, "nothing is started locally");
    assert_eq!(fake.runs(), 1);
    assert_eq!(outcome.stdout, "sandbox:echo hi");
    assert_eq!(outcome.execution, shell_contracts::ShellExecution::Confined);
}

#[tokio::test]
async fn the_sandbox_receives_the_session_directories_and_the_command_limits() {
    let fake = FakeRuntime::available();
    let host = mounted(Arc::clone(&fake), 4).await;
    let _ = offer(&host.context(), spawn("echo hi", false)).await.answer.unwrap();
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
    // 发起命令的工具也交给沙箱：Bash 只能在提权模式里运行。
    assert_eq!(request.tool, sandbox_execution_contracts::CommandTool::Bash);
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
    let ShellSandboxReturn::Finished(outcome) = answer.answer.unwrap() else {
        panic!("the background command was not given to the sandbox");
    };
    assert!(!answer.local, "nothing is started locally");
    // 后台命令没有时限，任务登记处通过终止来结束它。
    assert_eq!(fake.last_request.lock().unwrap().as_ref().unwrap().timeout, None);
    assert!(fake.last_request.lock().unwrap().as_ref().unwrap().background);
    assert_eq!(std::fs::read_to_string(path).unwrap(), "sandbox:sleep 10");
    assert_eq!(outcome.stdout, "");
    std::fs::remove_file(path).unwrap();
}

#[tokio::test]
async fn without_a_sandbox_the_command_tool_may_start_the_command_locally() {
    let fake = FakeRuntime::unavailable();
    let host = mounted(Arc::clone(&fake), 4).await;
    let answer = offer(&host.context(), spawn("echo hi", false)).await;
    // 沙箱不可用，并且配置允许：业务插件不接管，命令工具在本地启动。
    assert!(answer.local, "the command tool starts the command locally");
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
async fn bash_runs_outside_the_sandbox_when_the_elevated_mode_is_unavailable() {
    // 评估阶段就发现提权模式不可用：Bash 改在沙箱外执行，不看 `failIfUnavailable`。
    let fake = FakeRuntime::available().mode_unavailable();
    let host = mounted(Arc::clone(&fake), 4).await;
    let answer = offer(&host.context(), spawn("echo hi", false)).await;
    assert!(answer.local, "the command tool starts the command outside the sandbox");
    assert_eq!(fake.runs(), 0);
}

#[tokio::test]
async fn bash_runs_outside_the_sandbox_when_the_sandbox_cannot_start_it() {
    // 启动阶段才发现提权模式不可用：同样回退到沙箱外。
    let fake = FakeRuntime::available();
    *fake.start.lock().unwrap() = Some(sandbox_execution_contracts::SandboxStartError::ModeUnavailable(
        sandbox_execution_contracts::Mode::Elevated,
    ));
    let host = mounted(Arc::clone(&fake), 4).await;
    let answer = offer(&host.context(), spawn("echo hi", false)).await;
    assert!(answer.local, "the command tool starts the command outside the sandbox");
    assert_eq!(fake.runs(), 1);
}

#[tokio::test]
async fn a_command_without_a_session_is_not_started_and_not_moved_to_the_local_host() {
    let fake = FakeRuntime::available();
    let host = mounted(Arc::clone(&fake), 4).await;
    let mut request = spawn("echo hi", false);
    request.origin.session_id = None;
    let answer = offer(&host.context(), request).await;
    assert_eq!(refused(&answer), "the call has no session, so its directories are unknown");
    assert!(!answer.local);
    assert_eq!(fake.runs(), 0);
}

#[tokio::test]
async fn one_command_more_than_the_limit_is_refused_and_never_moved_to_the_local_host() {
    let fake = FakeRuntime::holding();
    let host = mounted(Arc::clone(&fake), 1).await;
    // 第一条前台命令在沙箱里运行，结束前一直占着名额。
    let first = tokio::spawn({
        let context = host.context();
        async move { offer(&context, spawn("sleep 10", false)).await }
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while fake.runs() == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let answer = offer(&host.context(), spawn("echo second", false)).await;
    assert_eq!(
        refused(&answer),
        "the sandbox orchestration is busy or retiring; the command was not started"
    );
    assert!(!answer.local);
    assert_eq!(fake.runs(), 1);
    // 命令结束后名额空出来。
    fake.release();
    assert!(matches!(
        first.await.unwrap().answer,
        Ok(ShellSandboxReturn::Finished(_))
    ));
    assert!(matches!(
        offer(&host.context(), spawn("echo third", false)).await.answer,
        Ok(ShellSandboxReturn::Finished(_))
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
