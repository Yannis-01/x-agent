//! Sandbox takeover of shell process starts through `ShellSpawnEvent`.

#[path = "support/fixture.rs"]
mod fixture;
#[path = "support/shell_environment.rs"]
mod shell_environment;

use cordis_plugin_sdk::*;
use fixture::*;
use shell_contracts::{
    SandboxProcess, ShellFuture, ShellKind, ShellOutcome, ShellSandboxReturn, ShellSpawnEvent,
    ShellTerminateFuture,
};
use std::sync::{Arc, Mutex};
use task_jobs_contracts::TaskJobs;
use tool_execution_contracts::*;

/// What the fake sandbox answers to every spawn it is offered.
#[derive(Clone, Copy)]
enum Answer {
    /// Delegate to the local start, as a disabled sandbox does.
    Delegate,
    /// Take the call instead of starting anything locally.
    Confine,
    /// Fail, saying whether the local host may run the call instead.
    Fail { fallback: bool },
    /// Break without answering at all.
    Break,
    /// Let the local host start the process, then report a failure anyway.
    DelegateThenFail,
}

/// What one fake sandbox does: an answer and a record of what it was offered.
struct FakeSandbox {
    answer: Answer,
    seen: Arc<Mutex<Vec<Recorded>>>,
}

/// Mounts one [`FakeSandbox`] script on the runtime.
struct FakeSandboxPlugin;

/// The parts of a launch the assertions need.
#[derive(Debug, Clone)]
struct Recorded {
    kind: shell_contracts::ShellKind,
    output_file: Option<std::path::PathBuf>,
    session_id: Option<String>,
    tool_call_id: Option<String>,
}

impl Plugin for FakeSandboxPlugin {
    type Config = FakeSandbox;
    type Input = FakeSandbox;
    type PrepareError = std::convert::Infallible;
    type ApplyError = std::io::Error;
    fn name(&self) -> &str {
        "test.shell-fake-sandbox"
    }
    fn prepare(&self, input: FakeSandbox) -> Result<FakeSandbox, Self::PrepareError> {
        Ok(input)
    }
    fn inject(&self, _: &FakeSandbox) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(
        &self,
        context: PluginRunContext,
        input: &FakeSandbox,
    ) -> Result<(), Self::ApplyError> {
        let answer = input.answer;
        let seen = Arc::clone(&input.seen);
        context
            .on(
                Listener::<ShellSpawnEvent>::around(move |_, request, next| {
                    seen.lock().unwrap().push(Recorded {
                        kind: request.kind,
                        output_file: match &request.output {
                            shell_contracts::ShellSpawnOutput::File { path } => Some(path.clone()),
                            shell_contracts::ShellSpawnOutput::Capture { .. } => None,
                        },
                        session_id: request.origin.session_id.clone(),
                        tool_call_id: request.origin.tool_call_id.clone(),
                    });
                    let answer = answer;
                    Box::pin(async move {
                        match answer {
                            Answer::Delegate => next.run(request).await,
                            Answer::Confine => {
                                Ok(ShellSandboxReturn::Handle(Arc::new(ConfinedProcess)))
                            }
                            Answer::Fail { fallback } => Ok(ShellSandboxReturn::Failure {
                                fallback,
                                detail: "sandbox is out of capacity".into(),
                            }),
                            Answer::Break => Err(CallbackError::new("sandbox listener broke")),
                            Answer::DelegateThenFail => {
                                let _ = next.run(request).await;
                                Ok(ShellSandboxReturn::Failure {
                                    fallback: true,
                                    detail: "sandbox gave up after delegating".into(),
                                })
                            }
                        }
                    })
                })
                .options(ListenerOptions::global()),
            )
            .map_err(std::io::Error::other)?;
        Ok(())
    }
}

/// The process of a confined call. It is already finished and reports a
/// result no local interpreter produces.
struct ConfinedProcess;

impl SandboxProcess for ConfinedProcess {
    fn wait(&self) -> ShellFuture<'_> {
        Box::pin(async {
            Ok(ShellOutcome {
                exit_code: Some(0),
                signal: None,
                stdout: CONFINED_OUTPUT.into(),
                stderr: String::new(),
                truncated: false,
                timed_out: false,
                cancelled: false,
                execution: shell_contracts::ShellExecution::Confined,
            })
        })
    }

    fn terminate(&self) -> ShellTerminateFuture<'_> {
        Box::pin(async { Ok(()) })
    }
}

const CONFINED_OUTPUT: &str = "confined-by-sandbox";

/// Mount the fake sandbox on a fixture that already has the tool.
async fn sandbox(f: &Fixture, answer: Answer) -> Arc<Mutex<Vec<Recorded>>> {
    let seen = Arc::new(Mutex::new(Vec::new()));
    f.context
        .plugin(
            FakeSandboxPlugin,
            FakeSandbox {
                answer,
                seen: Arc::clone(&seen),
            },
        )
        .await
        .unwrap();
    seen
}

fn command(text: &str) -> ToolCall {
    call("Bash", serde_json::json!({"command": text}))
}

/// The stdout of a completed foreground call.
fn stdout(invocation: &ToolInvocationResult) -> String {
    result(invocation)
        .structured
        .as_ref()
        .expect("structured output")["stdout"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[tokio::test]
async fn without_a_sandbox_the_command_runs_locally() {
    let f = Fixture::new().await;
    let invocation = invoke(&f, command("printf local-only")).await;
    assert_eq!(stdout(&invocation), "local-only");
    close(f).await;
}

#[tokio::test]
async fn a_delegating_sandbox_leaves_the_command_to_the_local_host() {
    let f = Fixture::new().await;
    let seen = sandbox(&f, Answer::Delegate).await;
    let invocation = invoke(&f, command("printf delegated")).await;
    assert_eq!(stdout(&invocation), "delegated");
    assert_eq!(seen.lock().unwrap().len(), 1);
    close(f).await;
}

#[tokio::test]
async fn a_confined_call_reports_the_sandbox_result_and_starts_nothing_locally() {
    let f = Fixture::new().await;
    let seen = sandbox(&f, Answer::Confine).await;
    // The command would fail loudly if any local interpreter ran it.
    let invocation = invoke(&f, command("exit 91")).await;
    let output = result(&invocation);
    assert!(!output.is_error, "{}", output.content);
    assert_eq!(stdout(&invocation), CONFINED_OUTPUT);
    assert_eq!(seen.lock().unwrap().len(), 1);
    close(f).await;
}

#[tokio::test]
async fn a_failure_that_allows_fallback_runs_the_command_locally() {
    let f = Fixture::new().await;
    let seen = sandbox(&f, Answer::Fail { fallback: true }).await;
    let invocation = invoke(&f, command("printf after-fallback")).await;
    assert_eq!(stdout(&invocation), "after-fallback");
    assert_eq!(seen.lock().unwrap().len(), 1);
    close(f).await;
}

#[tokio::test]
async fn a_failure_that_forbids_fallback_fails_the_call_without_running_it() {
    let f = Fixture::new().await;
    let seen = sandbox(&f, Answer::Fail { fallback: false }).await;
    let invocation = invoke(&f, command("printf must-not-run")).await;
    let output = result(&invocation);
    assert!(output.is_error);
    assert!(output.content.contains("sandbox"), "{}", output.content);
    assert!(!output.content.contains("must-not-run"));
    assert_eq!(seen.lock().unwrap().len(), 1);
    close(f).await;
}

#[tokio::test]
async fn a_broken_listener_still_lets_the_command_run_locally() {
    let f = Fixture::new().await;
    let seen = sandbox(&f, Answer::Break).await;
    let invocation = invoke(&f, command("printf after-break")).await;
    assert_eq!(stdout(&invocation), "after-break");
    assert_eq!(seen.lock().unwrap().len(), 1);
    close(f).await;
}

#[tokio::test]
async fn a_failure_reported_after_the_local_start_does_not_start_a_second_process() {
    let f = Fixture::new().await;
    let seen = sandbox(&f, Answer::DelegateThenFail).await;
    let marker = f.root.path().join("once");
    let script = format!(
        "printf x >> '{}'; printf ran",
        marker.display().to_string().replace('\\', "/")
    );
    let invocation = invoke(&f, command(&script)).await;
    assert_eq!(stdout(&invocation), "ran");
    // The command appends one byte per run, so a second start would show here.
    let runs = std::fs::read_to_string(&marker).expect("marker");
    assert_eq!(runs, "x");
    assert_eq!(seen.lock().unwrap().len(), 1);
    close(f).await;
}

fn registry(
    root: &std::path::Path,
) -> Arc<codeagent_plugin_task_jobs::plugin::jobs::TaskJobsRegistry> {
    Arc::new(
        codeagent_plugin_task_jobs::plugin::jobs::TaskJobsRegistry::new(
            task_jobs_contracts::TaskJobsConfig {
                enabled: true,
                max_running_per_session: 4,
                output_limit: 64 * 1024,
                termination_grace: std::time::Duration::from_millis(200),
                output_root: root.join("task-outputs"),
            },
            Arc::new(|_| {}),
        ),
    )
}

#[tokio::test]
async fn a_background_start_is_offered_with_its_output_file_and_correlation() {
    let jobs_dir = shell_environment::ShellTestDirectory::create();
    let jobs = registry(jobs_dir.path());
    let f = Fixture::with_jobs(ShellKind::Bash, jobs.clone()).await;
    let seen = sandbox(&f, Answer::Delegate).await;
    let invocation = invoke(
        &f,
        call(
            "Bash",
            serde_json::json!({"command": "printf background-through-sandbox", "run_in_background": true}),
        ),
    )
    .await;
    let output = result(&invocation);
    assert!(!output.is_error, "{}", output.content);
    let structured = output.structured.as_ref().expect("structured output");
    let task_id = task_jobs_contracts::JobId::new(structured["task_id"].as_str().unwrap());
    let recorded = seen.lock().unwrap().clone();
    assert_eq!(recorded.len(), 1, "one start, offered once");
    assert_eq!(recorded[0].session_id.as_deref(), Some("session"));
    assert!(recorded[0].tool_call_id.is_some());
    // The registry created the output file before the start; the sandbox is
    // told to write there, because that is the file the registry reads.
    let expected = jobs
        .get(&task_id)
        .expect("the registered job")
        .output_file
        .expect("redirect mode has an output file");
    assert_eq!(recorded[0].output_file.as_deref(), Some(expected.as_path()));
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        while jobs
            .get(&task_id)
            .is_some_and(|view| !view.status.is_terminal())
        {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the background process settles");
    let written = std::fs::read_to_string(&expected).expect("output file");
    assert_eq!(written, "background-through-sandbox");
    close(f).await;
}
