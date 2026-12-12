use super::*;
use sandbox_execution_contracts::EndReason;

fn run(stdout: &str) -> SandboxRunOutcome {
    SandboxRunOutcome {
        exit_code: Some(3),
        stdout: stdout.as_bytes().to_vec(),
        stderr: "err".as_bytes().to_vec(),
        truncated: true,
        timed_out: false,
        cancelled: false,
        end_reason: Some(EndReason::Exited),
        elapsed_ms: Some(12),
        reaped: Some(true),
        job_id: Some("job-1".into()),
    }
}

/// 一条已经结束的沙箱命令，按测试给的内容回答。
struct Finished(Result<SandboxRunOutcome, SandboxStartError>);

impl SandboxProcess for Finished {
    fn wait(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<SandboxRunOutcome, SandboxStartError>> + Send + '_>>
    {
        Box::pin(async move { self.0.clone() })
    }

    fn terminate(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<SandboxRunOutcome, SandboxStartError>> + Send + '_>>
    {
        Box::pin(async move { self.0.clone() })
    }
}

#[tokio::test]
async fn the_run_is_reported_as_a_confined_command() {
    let process = SandboxedProcess::new(Arc::new(Finished(Ok(run("out")))), None, None);
    let outcome = process.wait().await.unwrap();
    assert_eq!(outcome.exit_code, Some(3));
    assert_eq!(outcome.stdout, "out");
    assert_eq!(outcome.stderr, "err");
    assert!(outcome.truncated && !outcome.timed_out && !outcome.cancelled);
    assert_eq!(outcome.execution, ShellExecution::Confined);
}

#[tokio::test]
async fn output_that_is_not_utf8_is_not_an_error() {
    let mut run = run("");
    run.stdout = vec![0xff, b'a'];
    let process = SandboxedProcess::new(Arc::new(Finished(Ok(run))), None, None);
    assert_eq!(process.wait().await.unwrap().stdout, "\u{fffd}a");
}

#[tokio::test]
async fn a_timeout_inside_the_sandbox_is_reported_as_a_failure() {
    let mut run = run("");
    run.timed_out = true;
    let process = SandboxedProcess::new(Arc::new(Finished(Ok(run))), None, None);
    assert!(matches!(process.wait().await, Err(ShellError::Execution { .. })));
}

#[tokio::test]
async fn a_command_that_never_started_is_reported_as_rejected_by_the_sandbox() {
    let process = SandboxedProcess::new(
        Arc::new(Finished(Err(SandboxStartError::Rejected("busy".into())))),
        None,
        None,
    );
    assert!(matches!(process.wait().await, Err(ShellError::SandboxRejected { .. })));
}

#[tokio::test]
async fn a_background_command_writes_its_output_into_the_task_file() {
    let path = std::env::temp_dir()
        .join("codeagent-sandbox-test")
        .join("outcome-output")
        .join("task-output");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let _ = std::fs::remove_file(&path);
    let process = SandboxedProcess::new(Arc::new(Finished(Ok(run("out")))), Some(path.clone()), None);
    process.wait().await.unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "outerr");
    std::fs::remove_file(&path).unwrap();
}