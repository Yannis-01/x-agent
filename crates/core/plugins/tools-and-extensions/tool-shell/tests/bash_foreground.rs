#[path = "support/fixture.rs"]
mod fixture;
#[path = "support/shell_environment.rs"]
mod shell_environment;

use codeagent_plugin_task_jobs::plugin::jobs::TaskJobsRegistry;
use codeagent_plugin_tool_shell::BASH_TOOL_NAME;
use cordis_plugin_sdk::{InjectSpec, Listener, Plugin, PluginRunContext};
use core_contracts::SessionId;
use shell_contracts::*;
use std::sync::{Arc, Mutex};
use tool_execution_contracts::*;

use fixture::*;

fn background_registry(
    root: &std::path::Path,
) -> (
    Arc<dyn task_jobs_contracts::TaskJobs>,
    Arc<Mutex<Vec<task_jobs_contracts::JobEvent>>>,
) {
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    let registry = TaskJobsRegistry::new(
        task_jobs_contracts::TaskJobsConfig {
            enabled: true,
            max_running_per_session: 4,
            output_limit: 64 * 1024,
            termination_grace: std::time::Duration::from_millis(200),
            output_root: root.join("task-outputs"),
        },
        Arc::new(move |event| sink.lock().unwrap().push(event)),
    );
    (Arc::new(registry), events)
}

/// Mounts one environment contributor on the runtime of the fixture.
struct Contributor;
impl Plugin for Contributor {
    type Config = Listener<ToolEnvironmentEvent>;
    type Input = Self::Config;
    type PrepareError = std::convert::Infallible;
    type ApplyError = std::io::Error;
    fn name(&self) -> &str {
        "test.shell-environment-contributor"
    }
    fn prepare(&self, input: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(input)
    }
    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(
        &self,
        context: PluginRunContext,
        input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        context.on(input.clone()).map_err(std::io::Error::other)?;
        Ok(())
    }
}

#[tokio::test]
async fn a_contributed_variable_reaches_the_child_and_the_host_keeps_its_own() {
    let f = Fixture::configured(
        ShellKind::Bash,
        |options, _| {
            options
                .env
                .insert("SHELL_PROBE".into(), Some("host".into()));
        },
        Some(PreToolDecision::Allow),
    )
    .await;
    f.context
        .plugin(
            Contributor,
            Listener::<ToolEnvironmentEvent>::around(|_, request, next| {
                Box::pin(async move {
                    let collected = next.run(request).await?;
                    Ok(ToolEnvironmentContribution::new()
                        .set("CONTRIBUTED_PROBE", "ready")
                        .set("SHELL_PROBE", "contributor")
                        .over(&collected))
                })
            }),
        )
        .await
        .unwrap();
    let invocation = invoke(
        &f,
        call(
            BASH_TOOL_NAME,
            serde_json::json!({"command": "printf '%s|%s' \"$CONTRIBUTED_PROBE\" \"$SHELL_PROBE\""}),
        ),
    )
    .await;
    let output = result(&invocation);
    assert_eq!(output.structured.as_ref().unwrap()["stdout"], "ready|host");
    close(f).await;
}

#[tokio::test]
async fn bash_runs_foreground_command_with_cwd_env_and_merged_output() {
    let f = Fixture::configured(
        ShellKind::Bash,
        |options, _| {
            options
                .env
                .insert("SHELL_PROBE".into(), Some("显式 'quoted'".into()));
        },
        Some(PreToolDecision::Allow),
    )
    .await;
    let invocation = f
        .service
        .prepare(
            call(
                BASH_TOOL_NAME,
                serde_json::json!({"command": "printf 'out:'; printf '%s' \"$SHELL_PROBE\"; printf ':err' >&2; printf ':%s' \"${PWD##*/}\"; exit 7", "description": "probe"}),
            ),
            call_context(&f),
        )
        .await
        .unwrap();
    let invocation = match invocation {
        ToolPreparation::Ready(prepared) => f.service.invoke(prepared).await.unwrap(),
        ToolPreparation::Finished(result) => result,
    };
    let output = result(&invocation);
    // 对齐参考实现 commandSemantics：非零退出即失败。
    assert!(output.is_error);
    let structured = output.structured.as_ref().unwrap();
    assert_eq!(structured["exit_code"], 7);
    assert_eq!(structured["stderr"], "");
    let expected = format!(
        "out:显式 'quoted':err:{}",
        f.root.path().file_name().unwrap().to_string_lossy()
    );
    assert_eq!(structured["stdout"], expected);
    assert!(output.content.ends_with("Exit code 7"));
    assert_eq!(f.seen.lock().unwrap().len(), 1);
    assert_eq!(
        f.seen.lock().unwrap()[0].effective_arguments()["timeout"],
        120000
    );
    assert_eq!(
        f.seen.lock().unwrap()[0].call().arguments["description"],
        "probe"
    );
    close(f).await;
}

#[tokio::test]
async fn bash_before_policy_deny_blocks_native_execution() {
    let f = Fixture::configured(
        ShellKind::Bash,
        |_, _| {},
        Some(PreToolDecision::Deny {
            code: None,
            reason: "blocked".into(),
        }),
    )
    .await;
    let invocation = invoke(
        &f,
        call(
            BASH_TOOL_NAME,
            serde_json::json!({"command": "printf leaked > leaked.txt"}),
        ),
    )
    .await;
    assert!(matches!(
        invocation.outcome(),
        Ok(ToolOutcome::Denied { .. })
    ));
    assert!(!f.root.path().join("leaked.txt").exists());
    close(f).await;
}

#[tokio::test]
async fn bash_without_before_policy_rejects_required_producer() {
    let f = Fixture::missing_policy_for(ShellKind::Bash).await;
    let invocation = invoke(
        &f,
        call(BASH_TOOL_NAME, serde_json::json!({"command": "printf x"})),
    )
    .await;
    assert!(matches!(
        invocation.outcome(),
        Err(ToolRuntimeError::Unavailable)
    ));
    close(f).await;
}

#[tokio::test]
async fn bash_invalid_input_is_rejected_before_policy() {
    let f = Fixture::new().await;
    let invocation = invoke(&f, call(BASH_TOOL_NAME, serde_json::json!({"command": ""}))).await;
    assert!(matches!(
        invocation.outcome(),
        Err(ToolRuntimeError::InvalidInput { .. })
    ));
    assert!(f.seen.lock().unwrap().is_empty());
    close(f).await;
}

#[tokio::test]
async fn bash_without_a_registry_times_out_and_terminates_the_command() {
    let f = Fixture::new().await;
    let started = std::time::Instant::now();
    let invocation = invoke(
        &f,
        call(
            BASH_TOOL_NAME,
            serde_json::json!({"command": "printf ready > started; while :; do :; done", "timeout": 300}),
        ),
    )
    .await;
    let elapsed = started.elapsed();
    assert!(elapsed < std::time::Duration::from_secs(5));
    match invocation.outcome() {
        Ok(ToolOutcome::Completed(result)) => {
            assert!(result.is_error);
            assert_eq!(result.structured.as_ref().unwrap()["timed_out"], true);
        }
        other => panic!("expected timed-out completion, got {other:?}"),
    }
    close(f).await;
}

/// 长命令执行期间按 300ms 节流发布进度：`output` 是距上次上报的增量，
/// `lineCount` 是累计行数，没有新增输出的心跳也照常发出。
#[tokio::test]
async fn bash_streams_output_progress_for_long_running_commands() {
    let f = Fixture::new().await;
    let invocation = invoke(
        &f,
        call(
            BASH_TOOL_NAME,
            serde_json::json!({"command": "echo line-1; sleep 1; echo line-2; sleep 1", "timeout": 15000}),
        ),
    )
    .await;
    assert!(!result(&invocation).is_error);
    let progress = f.progress.lock().unwrap().clone();
    assert!(
        progress.len() >= 4,
        "expected a snapshot every 300ms, got {:?}",
        progress.len()
    );
    let first = &progress[0];
    assert_eq!(first.channel, "output");
    assert!(
        first.delta["elapsedTime"].as_f64().unwrap() < 2.0,
        "progress is reported from the start, not after a quiet period",
    );
    // 命令一开始的输出可能赶在首个周期之前或之后到达；只要求它最终被完整上报。
    let concatenated: String = progress
        .iter()
        .filter_map(|snapshot| snapshot.delta["output"].as_str())
        .collect();
    assert_eq!(
        concatenated, "line-1\nline-2\n",
        "deltas partition the output"
    );
    let last = progress.last().unwrap();
    let full = last.delta["fullOutput"].as_str().unwrap();
    assert_eq!(full, "line-1\nline-2\n");
    assert_eq!(last.delta["lineCount"], 2, "line count is cumulative");
    assert_eq!(last.delta["byteCount"], full.len() as u64);
    assert_eq!(
        last.delta["output"], "",
        "a heartbeat without new output carries an empty delta",
    );
    close(f).await;
}

/// 短命令在首个进度周期（300ms）内结束，不产生任何进度事件。
#[tokio::test]
async fn bash_emits_no_progress_for_short_commands() {
    let f = Fixture::new().await;
    let invocation = invoke(
        &f,
        call(
            BASH_TOOL_NAME,
            serde_json::json!({"command": "printf quick"}),
        ),
    )
    .await;
    assert!(!result(&invocation).is_error);
    assert!(f.progress.lock().unwrap().is_empty());
    close(f).await;
}

#[tokio::test]
async fn bash_restart_after_a_timeout_is_explained_and_runs_as_a_task() {
    let jobs_dir = shell_environment::ShellTestDirectory::create();
    let (jobs, _events) = background_registry(jobs_dir.path());
    let f = Fixture::with_jobs(ShellKind::Bash, jobs.clone()).await;
    let marker = f.root.path().join("done");
    let script = format!(
        "sleep 1; printf finished > '{}'",
        marker.display().to_string().replace('\\', "/")
    );
    let invocation = invoke(
        &f,
        call(
            BASH_TOOL_NAME,
            serde_json::json!({"command": script, "timeout": 300}),
        ),
    )
    .await;
    let output = result(&invocation);
    assert!(!output.is_error);
    assert!(
        output.content.contains("restarted in the background"),
        "the model learns that the command was restarted: {}",
        output.content
    );
    let structured = output.structured.as_ref().expect("structured output");
    assert_eq!(structured["status"], "background");
    let task_id = structured["task_id"].as_str().expect("task id");
    assert_eq!(
        jobs.get(&task_jobs_contracts::JobId::new(task_id))
            .expect("the restart is registered")
            .status,
        task_jobs_contracts::JobStatus::Running
    );
    // The foreground attempt was terminated; only the restart can finish.
    assert!(!marker.exists());
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        while !marker.exists() {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the restarted command runs to completion");
    close(f).await;
}

#[tokio::test]
async fn a_call_without_background_permission_never_restarts_the_command() {
    let jobs_dir = shell_environment::ShellTestDirectory::create();
    let (jobs, _events) = background_registry(jobs_dir.path());
    let f = Fixture::with_jobs(ShellKind::Bash, jobs.clone()).await;
    let invocation = invoke_without_background(
        &f,
        call(
            BASH_TOOL_NAME,
            serde_json::json!({"command": "while :; do :; done", "timeout": 300}),
        ),
    )
    .await;
    match invocation.outcome() {
        Ok(ToolOutcome::Completed(result)) => {
            assert!(result.is_error);
            assert_eq!(result.structured.as_ref().unwrap()["timed_out"], true);
        }
        other => panic!("expected a timed-out completion, got {other:?}"),
    }
    assert!(
        jobs.list(&SessionId::from("session".to_owned())).is_empty(),
        "no task is registered when the caller withheld background permission"
    );
    close(f).await;
}

#[tokio::test]
async fn a_pure_wait_is_never_restarted_as_a_background_task() {
    let jobs_dir = shell_environment::ShellTestDirectory::create();
    let (jobs, _events) = background_registry(jobs_dir.path());
    let f = Fixture::with_jobs(ShellKind::Bash, jobs.clone()).await;
    let invocation = invoke(
        &f,
        call(
            BASH_TOOL_NAME,
            serde_json::json!({"command": "sleep 30", "timeout": 300}),
        ),
    )
    .await;
    match invocation.outcome() {
        Ok(ToolOutcome::Completed(result)) => {
            assert!(result.is_error);
            assert_eq!(result.structured.as_ref().unwrap()["timed_out"], true);
        }
        other => panic!("expected a timed-out completion, got {other:?}"),
    }
    assert!(jobs.list(&SessionId::from("session".to_owned())).is_empty());
    close(f).await;
}
