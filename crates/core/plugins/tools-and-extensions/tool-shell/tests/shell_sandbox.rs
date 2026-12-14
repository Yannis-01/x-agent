//! Sandbox takeover of shell process starts through `ShellSpawnEvent`.

#[path = "support/fixture.rs"]
mod fixture;
#[path = "support/shell_environment.rs"]
mod shell_environment;

use cordis_plugin_sdk::*;
use fixture::*;
use shell_contracts::{ShellKind, ShellOutcome, ShellSandboxReturn, ShellSpawnEvent};
use std::sync::{Arc, Mutex};
use task_jobs_contracts::TaskJobs;
use tool_execution_contracts::*;

/// What the fake sandbox answers to every spawn it is offered.
#[derive(Clone, Copy)]
enum Answer {
    /// Delegate to the local start, as a disabled sandbox does.
    Delegate,
    /// Take the call and answer with the command's final result.
    Confine,
    /// Settle the call as refused, without running anything.
    Refuse,
    /// Answer `Local` without passing the call on, so the caller starts it.
    AnswerLocal,
    /// Break without answering at all.
    Break,
    /// Let the local host start the process, then answer with a result anyway.
    DelegateThenAnswer,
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
                            Answer::Confine => Ok(ShellSandboxReturn::Finished(confined())),
                            Answer::Refuse => Ok(ShellSandboxReturn::Finished(refused())),
                            Answer::AnswerLocal => Ok(ShellSandboxReturn::Local),
                            Answer::Break => Err(CallbackError::new("sandbox listener broke")),
                            Answer::DelegateThenAnswer => {
                                let _ = next.run(request).await;
                                Ok(ShellSandboxReturn::Finished(confined()))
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

/// The final result of a call the fake sandbox claims to have run.
fn confined() -> ShellOutcome {
    ShellOutcome {
        exit_code: Some(0),
        signal: None,
        stdout: CONFINED_OUTPUT.into(),
        stderr: String::new(),
        truncated: false,
        timed_out: false,
        cancelled: false,
        execution: shell_contracts::ShellExecution::Confined,
    }
}

const CONFINED_OUTPUT: &str = "confined-by-sandbox";

/// A refused call: nothing ran, and the reason is the result.
fn refused() -> ShellOutcome {
    ShellOutcome {
        exit_code: Some(126),
        signal: None,
        stdout: String::new(),
        stderr: "sandbox is out of capacity".into(),
        truncated: false,
        timed_out: false,
        cancelled: false,
        execution: shell_contracts::ShellExecution::Confined,
    }
}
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
async fn a_local_answer_runs_the_command_locally() {
    let f = Fixture::new().await;
    let seen = sandbox(&f, Answer::AnswerLocal).await;
    let invocation = invoke(&f, command("printf answered-local")).await;
    assert_eq!(stdout(&invocation), "answered-local");
    assert_eq!(seen.lock().unwrap().len(), 1);
    close(f).await;
}

#[tokio::test]
async fn a_refused_call_reports_the_reason_and_runs_nothing() {
    let f = Fixture::new().await;
    let seen = sandbox(&f, Answer::Refuse).await;
    let invocation = invoke(&f, command("printf must-not-run")).await;
    // A refusal is the command's result: a nonzero exit whose reason is the
    // sandbox's own, and no interpreter ever ran the script.
    let output = result(&invocation);
    assert!(output.content.contains("sandbox is out of capacity"), "{}", output.content);
    assert_eq!(output.structured.as_ref().unwrap()["exit_code"].as_i64(), Some(126));
    assert!(!output.content.contains("must-not-run"));
    assert_eq!(seen.lock().unwrap().len(), 1);
    close(f).await;
}

#[tokio::test]
async fn a_broken_listener_fails_the_call_without_running_it() {
    let f = Fixture::new().await;
    let seen = sandbox(&f, Answer::Break).await;
    let invocation = invoke(&f, command("printf after-break")).await;
    let output = result(&invocation);
    assert!(output.is_error, "a listener that could not answer cannot be trusted to have left the command alone");
    assert!(!output.content.contains("after-break"));
    assert_eq!(seen.lock().unwrap().len(), 1);
    close(f).await;
}

#[tokio::test]
async fn an_answer_reported_after_the_local_start_keeps_the_process_that_started() {
    let f = Fixture::new().await;
    let seen = sandbox(&f, Answer::DelegateThenAnswer).await;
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
