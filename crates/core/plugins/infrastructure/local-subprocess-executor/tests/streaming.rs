//! Long-lived streaming process behavior of the local provider.

use codeagent_plugin_local_subprocess_executor::LocalStreamingProcessLauncher;
use std::{
    ffi::OsString,
    io::{BufRead, Write},
    path::PathBuf,
};
use subprocess_contracts::{
    StreamingProcessError, StreamingProcessLauncher, StreamingProcessSpec, SubprocessEnvironment,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

fn fixture_spec() -> StreamingProcessSpec {
    let mut env = SubprocessEnvironment::new();
    env.insert(
        OsString::from("CODEAGENT_STREAMING_FIXTURE"),
        Some(OsString::from("1")),
    );
    StreamingProcessSpec {
        program: std::env::current_exe().unwrap(),
        args: vec![
            OsString::from("--exact"),
            OsString::from("streaming_fixture"),
            OsString::from("--nocapture"),
        ],
        cwd: std::env::current_dir().unwrap(),
        env,
    }
}

/// Acts as the server: echoes each input line and exits when stdin closes.
#[test]
fn streaming_fixture() {
    if std::env::var_os("CODEAGENT_STREAMING_FIXTURE").is_none() {
        return;
    }
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if writeln!(stdout, "echo:{line}").is_err() || stdout.flush().is_err() {
            break;
        }
    }
}

#[tokio::test]
async fn keeps_pipes_open_until_the_process_exits() {
    let launcher = LocalStreamingProcessLauncher;
    let mut process = launcher.start(fixture_spec()).await.unwrap();
    let pipes = process.take_pipes().expect("the process starts with pipes");
    assert!(
        process.take_pipes().is_none(),
        "pipes can only be taken once"
    );
    assert!(pipes.stderr.is_some());

    let mut stdin = pipes.stdin;
    let mut stdout = BufReader::new(pipes.stdout);
    stdin.write_all(b"hello\n").await.unwrap();
    stdin.flush().await.unwrap();
    let mut line = String::new();
    loop {
        line.clear();
        let read = stdout.read_line(&mut line).await.unwrap();
        assert!(read > 0, "the server closed stdout before echoing");
        if line.starts_with("echo:") {
            break;
        }
    }
    assert_eq!(line, "echo:hello\n");

    drop(stdin);
    let exit = process.wait().await.unwrap();
    assert_eq!(exit.exit_code, Some(0));
    assert_eq!(process.wait().await.unwrap(), exit);
}

#[tokio::test]
async fn terminate_is_idempotent_and_wait_returns_the_same_exit() {
    let launcher = LocalStreamingProcessLauncher;
    let mut process = launcher.start(fixture_spec()).await.unwrap();
    drop(process.take_pipes());
    let first = process.terminate().await.unwrap();
    let second = process.terminate().await.unwrap();
    assert_eq!(first, second);
    assert_eq!(process.wait().await.unwrap(), first);
}

#[tokio::test]
async fn reports_spawn_and_spec_failures() {
    let launcher = LocalStreamingProcessLauncher;

    let mut missing = fixture_spec();
    missing.program = PathBuf::from(if cfg!(windows) {
        r"C:\missing\server.exe"
    } else {
        "/missing/server"
    });
    assert!(matches!(
        launcher.start(missing).await,
        Err(StreamingProcessError::Spawn { .. })
    ));

    let mut relative = fixture_spec();
    relative.program = PathBuf::from("relative-server");
    assert!(matches!(
        launcher.start(relative).await,
        Err(StreamingProcessError::InvalidSpec { .. })
    ));
}
