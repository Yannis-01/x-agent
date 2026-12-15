//! 端到端：真实的命令工具、任务登记处和业务插件一起工作。进沙箱的命令由
//! 沙箱运行，命令工具照常等待结果、照常管理后台任务。
pub mod support;

use codeagent_plugin_local_subprocess_executor::{
    LocalSubprocessExecutorPlugin, LocalSubprocessHost, LocalSubprocessHostConfig,
};
use codeagent_plugin_observability_service::{OperationRecordLimits, OperationRecordsHost};
use codeagent_plugin_task_jobs::plugin::jobs::TaskJobsRegistry;
use codeagent_plugin_tool_runtime::{
    ToolRuntimeHost, ToolRuntimeLimits, ToolRuntimeProviderPlugin,
};
use codeagent_plugin_tool_shell::{
    PowerShellEdition, ShellExecutorConfig, ShellExecutorPlugin, ShellExecutorPluginConfig,
    ShellForegroundOptions, ShellToolConfig, ToolShellConfig, ToolShellPlugin,
};
use cordis_plugin_sdk::{FiberHandle, PreparedPlugin, Runtime};
use core_contracts::CallContext;
use shell_contracts::ShellKind;
use std::{num::NonZeroUsize, path::PathBuf, sync::Arc, time::Duration};
use support::*;
use task_jobs_contracts::TaskJobs;
use tool_execution_contracts::{
    ToolAccessPolicy, ToolAuthority, ToolCall, ToolCallContext, ToolGateway, ToolOutcome,
    ToolPreparation, ToolRegistrationOptions, ToolRegistrationOwner, ToolRuntimeService,
    ToolSourceId,
};

/// 挂载后的各个组件；测试结束前一直持有。
struct Mounted {
    service: Arc<ToolRuntimeService>,
    authority: Arc<ToolAuthority>,
    jobs: Arc<TaskJobsRegistry>,
    _owners: Vec<FiberHandle>,
    _host: Arc<ToolRuntimeHost>,
    _native: LocalSubprocessHost,
}

/// 本机的 Bash，与命令工具自己的测试使用同样的查找方式。
fn bash() -> Option<OsStringLike> {
    let directories: Vec<PathBuf> =
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .filter(|path| path.is_absolute())
            .collect();
    #[cfg(windows)]
    {
        directories
            .iter()
            .filter(|directory| directory.join("git.exe").is_file())
            .filter_map(|directory| directory.parent().map(|root| root.join("bin/bash.exe")))
            .find(|path| path.is_file())
            .map(|path| path.into_os_string())
    }
    #[cfg(not(windows))]
    {
        directories
            .iter()
            .map(|directory| directory.join("bash"))
            .chain([PathBuf::from("/bin/bash"), PathBuf::from("/usr/bin/bash")])
            .find(|path| path.is_file())
            .map(|path| path.into_os_string())
    }
}

type OsStringLike = std::ffi::OsString;

fn nonzero(value: usize) -> NonZeroUsize {
    NonZeroUsize::new(value).unwrap()
}

async fn mount(runtime: Arc<FakeRuntime>, directory: PathBuf) -> Mounted {
    let authority = Arc::new(ToolAuthority::new());
    let host = Arc::new(
        ToolRuntimeHost::new(
            Arc::clone(&authority),
            ToolRuntimeLimits {
                max_json_depth: nonzero(32),
                cancellation_poll: Duration::from_millis(2),
                progress_interval: Duration::from_millis(20),
                governance_timeout: Some(Duration::from_secs(2)),
            },
            tokio::runtime::Handle::current(),
            OperationRecordsHost::new(OperationRecordLimits {
                max_operations: nonzero(256),
                max_active: nonzero(128),
                max_marks: nonzero(32),
                max_query: nonzero(256),
                max_storage_bytes: nonzero(4 * 1024 * 1024),
            })
            .unwrap()
            .recorder(),
        )
        .unwrap(),
    );
    let runtime_host = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime_host.context();
    let mut owners = Vec::new();
    owners.push(
        context
            .spawn(PreparedPlugin::prepare(ToolRuntimeProviderPlugin, Arc::clone(&host)).unwrap())
            .await
            .unwrap(),
    );
    let native = LocalSubprocessHost::new(LocalSubprocessHostConfig {
        capacity: nonzero(8),
        retirement_observation_timeout: Duration::from_secs(5),
        post_kill_confirmation_timeout: Duration::from_secs(3),
    })
    .unwrap();
    let executor = native.executor();
    owners.push(
        context
            .plugin(LocalSubprocessExecutorPlugin, executor)
            .await
            .unwrap(),
    );
    owners.push(
        context
            .plugin(
                ShellExecutorPlugin,
                ShellExecutorPluginConfig {
                    shell: ShellExecutorConfig {
                        bash: bash(),
                        powershell: None,
                        termination_grace: Duration::from_secs(1),
                    },
                    max_in_flight: nonzero(8),
                    retirement_observation_timeout: Duration::from_secs(5),
                },
            )
            .await
            .unwrap(),
    );
    // 业务插件依赖权限插件的目录查询和执行插件，先于命令工具挂载。
    mount_scope(&context).await;
    mount_runtime_service(&context, runtime).await;
    owners.push(mount_orchestration(&runtime_host, 8).await);
    let jobs = Arc::new(TaskJobsRegistry::new(
        task_jobs_contracts::TaskJobsConfig {
            enabled: true,
            max_running_per_session: 4,
            output_limit: 64 * 1024,
            termination_grace: Duration::from_millis(200),
            output_root: directory.join("task-outputs"),
        },
        Arc::new(|_event| {}),
    ));
    owners.push(
        context
            .plugin(
                ToolShellPlugin,
                ToolShellConfig {
                    scope: authority.root_scope(),
                    shells: vec![ShellToolConfig {
                        kind: ShellKind::Bash,
                        registration: ToolRegistrationOptions::new(
                            ToolRegistrationOwner::new(),
                            ToolSourceId::new("test/sandbox").unwrap(),
                        ),
                        required_capabilities: Vec::new(),
                        options: ShellForegroundOptions {
                            cwd: directory.clone(),
                            env: Default::default(),
                            output_limit_bytes: nonzero(65_536),
                            powershell_edition: PowerShellEdition::Unknown,
                            powershell_available: false,
                            entrypoint: None,
                            embedded_search_tools: None,
                        },
                        jobs: Some(jobs.clone()),
                        required_before: Vec::new(),
                    }],
                },
            )
            .await
            .unwrap(),
    );
    let service = {
        let found = context.get::<ToolRuntimeService>().ok();
        found
            .map(|service| Arc::clone(service.trace(context.clone()).original()))
            .unwrap()
    };
    Mounted {
        service,
        authority,
        jobs,
        _owners: owners,
        _host: host,
        _native: native,
    }
}

fn call(command: &str, background: bool) -> ToolCall {
    let mut arguments = serde_json::json!({"command": command, "timeout": 10_000});
    if background {
        arguments["run_in_background"] = serde_json::json!(true);
    }
    ToolCall {
        call_id: "call-1".into(),
        name: tool_execution_contracts::ToolName::new("Bash").unwrap(),
        arguments,
    }
}

fn call_context(mounted: &Mounted) -> ToolCallContext {
    let caller = mounted
        .authority
        .caller("caller".into(), "session".into(), vec![])
        .unwrap();
    let access = ToolAccessPolicy::new(
        caller,
        mounted.authority.root_scope(),
        None,
        Default::default(),
    )
    .unwrap();
    let mut request = CallContext::new(
        "request".into(),
        "trace".into(),
        std::time::Instant::now() + Duration::from_secs(20),
        "alice".into(),
    );
    request.session_id = Some(core_contracts::SessionId::from("session".to_owned()));
    ToolCallContext::new(request, access).unwrap()
}

async fn invoke(mounted: &Mounted, call: ToolCall) -> tool_execution_contracts::ToolResult {
    let result = match mounted
        .service
        .prepare(call, call_context(mounted))
        .await
        .unwrap()
    {
        ToolPreparation::Ready(prepared) => mounted.service.invoke(prepared).await.unwrap(),
        ToolPreparation::Finished(result) => result,
    };
    match result.outcome() {
        Ok(ToolOutcome::Completed(result)) => result.clone(),
        other => panic!("the call did not complete: {other:?}"),
    }
}

/// 测试用的目录，测试结束时删除自己建的内容。
struct Directory(PathBuf);

impl Directory {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir()
            .join("codeagent-sandbox-test")
            .join("command-tool")
            .join(name);
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn a_foreground_command_runs_in_the_sandbox_and_the_tool_reports_its_output() {
    let Some(_) = bash() else {
        // 本机没有 Bash 时无法通过真实的命令工具验证。
        return;
    };
    let directory = Directory::new("foreground");
    let fake = FakeRuntime::available();
    let mounted = mount(Arc::clone(&fake), directory.0.clone()).await;
    let result = invoke(&mounted, call("echo hi", false)).await;
    assert_eq!(result.content, "sandbox:echo hi");
    assert_eq!(fake.runs(), 1);
}

#[tokio::test]
async fn a_background_command_runs_in_the_sandbox_and_its_output_reaches_the_task_file() {
    let Some(_) = bash() else {
        return;
    };
    let directory = Directory::new("background");
    let fake = FakeRuntime::available();
    let mounted = mount(Arc::clone(&fake), directory.0.clone()).await;
    let result = invoke(&mounted, call("sleep 10", true)).await;
    let task_id = result
        .structured
        .as_ref()
        .and_then(|value| value["task_id"].as_str())
        .expect("the tool reports the background task")
        .to_owned();
    assert_eq!(
        fake.runs(),
        1,
        "the background command was started in the sandbox"
    );
    let id = task_jobs_contracts::JobId::new(&task_id);
    tokio::time::timeout(Duration::from_secs(20), async {
        while mounted
            .jobs
            .get(&id)
            .is_some_and(|view| !view.status.is_terminal())
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the background task settles");
    let output_file = mounted
        .jobs
        .get(&id)
        .and_then(|view| view.output_file)
        .expect("the task has an output file");
    assert_eq!(
        std::fs::read_to_string(&output_file).unwrap(),
        "sandbox:sleep 10"
    );
}

#[tokio::test]
async fn without_a_sandbox_the_command_tool_runs_the_command_locally() {
    let Some(_) = bash() else {
        return;
    };
    let directory = Directory::new("fallback");
    let fake = FakeRuntime::unavailable();
    let mounted = mount(Arc::clone(&fake), directory.0.clone()).await;
    let result = invoke(&mounted, call("echo outside", false)).await;
    assert_eq!(result.content.trim(), "outside");
    assert_eq!(fake.runs(), 0);
}
