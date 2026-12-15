use super::*;
use crate::command::LaunchOutput;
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

/// 一条后台命令的启动内容，输出写进这个文件。
fn background(path: &std::path::Path) -> Launch {
    Launch {
        program: std::path::PathBuf::from("bash"),
        args: Vec::new(),
        cwd: std::path::PathBuf::from("/work"),
        env: Default::default(),
        timeout: None,
        output: LaunchOutput::File { path: path.to_path_buf() },
    }
}

/// 一条前台命令的启动内容，输出保留在内存里。
fn foreground() -> Launch {
    Launch {
        program: std::path::PathBuf::from("bash"),
        args: Vec::new(),
        cwd: std::path::PathBuf::from("/work"),
        env: Default::default(),
        timeout: None,
        output: LaunchOutput::Capture { max_bytes: 4096 },
    }
}

#[tokio::test]
async fn the_run_is_reported_as_a_confined_command() {
    let answer = settled(Ok(run("out")), &foreground()).await;
    let ShellSandboxReturn::Finished(outcome) = answer else {
        panic!("a finished run is a final result");
    };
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
    let answer = settled(Ok(run), &foreground()).await;
    let ShellSandboxReturn::Finished(outcome) = answer else {
        panic!("a finished run is a final result");
    };
    assert_eq!(outcome.stdout, "\u{fffd}a");
}

#[tokio::test]
async fn a_timeout_inside_the_sandbox_is_reported_as_a_failure() {
    let mut run = run("");
    run.timed_out = true;
    let answer = settled(Ok(run), &foreground()).await;
    assert!(matches!(answer, ShellSandboxReturn::Finished(outcome) if outcome.timed_out));
}

#[tokio::test]
async fn a_command_that_never_started_is_reported_as_rejected_by_the_sandbox() {
    let answer = settled(Err(SandboxStartError::Rejected("busy".into())), &foreground()).await;
    assert!(matches!(answer, ShellSandboxReturn::Finished(outcome)
        if outcome.exit_code == Some(REFUSED_EXIT_CODE) && outcome.stderr.contains("busy")));
}

#[tokio::test]
async fn a_refusal_is_the_final_result_of_a_command_that_never_ran() {
    let answer = refused("the command was not run".into());
    let ShellSandboxReturn::Finished(outcome) = answer else {
        panic!("a refusal settles the call");
    };
    assert_eq!(outcome.exit_code, Some(REFUSED_EXIT_CODE));
    assert_eq!(outcome.stderr, "the command was not run");
    assert!(outcome.stdout.is_empty());
    assert!(!outcome.timed_out && !outcome.cancelled);
    assert_eq!(outcome.execution, ShellExecution::Confined);
}

#[tokio::test]
async fn a_background_command_writes_its_output_into_the_task_file() {
    let path = std::env::temp_dir()
        .join("codeagent-sandbox-test")
        .join("outcome-output")
        .join("task-output");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let _ = std::fs::remove_file(&path);
    let answer = settled(Ok(run("out")), &background(&path)).await;
    assert!(matches!(answer, ShellSandboxReturn::Finished(_)));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "outerr");
    std::fs::remove_file(path).unwrap();
}
