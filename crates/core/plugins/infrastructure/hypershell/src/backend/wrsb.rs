//! The WinRestrictedSandbox backend: one `wrsb.exe` process per command.
//!
//! The request goes in through standard input. The command's output comes
//! back on standard output and standard error, with one run-end record on the
//! last line of standard output. Standard-input requests, the `domains` field
//! and concurrent runs need WinRestrictedSandbox's pending changes.

pub mod request;
pub mod result;

use super::{SandboxBackend, StartFuture, effective_mode, start_error};
use request::{RequestContext, build_request};
use result::{EXIT_NOT_FOUND, EXIT_REJECTED, RunResult, outcome, split_stdout};
use sandbox_execution_contracts::{
    Implementation, Mode, SandboxProcess, SandboxRunOutcome, SandboxRunRequest,
    SandboxStartError, SandboxUnavailable,
};
use std::{
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    process::Stdio,
    sync::Arc,
    time::Instant,
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};

/// Exit code for a sandbox failure or an output overrun.
const EXIT_SANDBOX_ERROR: i32 = 125;

/// The WinRestrictedSandbox program behind the common backend interface.
pub struct WinRestrictedBackend {
    program: PathBuf,
    state_directory: PathBuf,
}

impl WinRestrictedBackend {
    /// `program` is `wrsb.exe`; `state_directory` is where it keeps run records.
    pub fn new(program: PathBuf, state_directory: PathBuf) -> Self {
        Self {
            program,
            state_directory,
        }
    }
}

/// Elevated needs the one-time administrator setup, which leaves a marker and
/// the sandbox users file in the state directory.
fn setup_is_complete(state_directory: &Path) -> bool {
    state_directory
        .join(".sandbox")
        .join("setup_marker.json")
        .is_file()
        && state_directory
            .join(".sandbox-secrets")
            .join("sandbox_users.json")
            .is_file()
}

/// How the wait for the sandbox process ended.
enum WaitEnd {
    Exited(Option<i32>),
    TimedOut,
    Cancelled,
}

/// Wait for the sandbox process, ending it when the caller's deadline or
/// cancellation arrives. Killing the sandbox process ends the command's whole
/// process tree through the sandbox's job object.
async fn wait_for(
    child: &mut tokio::process::Child,
    deadline: Option<Instant>,
    cancellation: &core_contracts::CancellationToken,
) -> WaitEnd {
    // The borrow of `child` ends with this block, so it can be killed after it.
    let status = {
        let waiting = child.wait();
        tokio::pin!(waiting);
        loop {
            tokio::select! {
                biased;
                status = &mut waiting => break Some(status),
                _ = tokio::time::sleep(std::time::Duration::from_millis(10)) => {
                    if cancellation.is_cancelled()
                        || deadline.is_some_and(|deadline| Instant::now() >= deadline)
                    {
                        break None;
                    }
                }
            }
        }
    };
    let Some(status) = status else {
        let _ = child.kill().await;
        return if cancellation.is_cancelled() {
            WaitEnd::Cancelled
        } else {
            WaitEnd::TimedOut
        };
    };
    WaitEnd::Exited(status.ok().and_then(|status| status.code()))
}
async fn read_all<R: AsyncRead + Unpin>(reader: Option<R>) -> Vec<u8> {
    let mut bytes = Vec::new();
    if let Some(mut reader) = reader {
        let _ = reader.read_to_end(&mut bytes).await;
    }
    bytes
}

/// A run that has already ended.
struct Finished(SandboxRunOutcome);

impl SandboxProcess for Finished {
    fn wait(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<SandboxRunOutcome, SandboxStartError>> + Send + '_>>
    {
        Box::pin(async move { Ok(self.0.clone()) })
    }
}

impl SandboxBackend for WinRestrictedBackend {
    fn implementation(&self) -> Implementation {
        Implementation::WinRestricted
    }

    fn installed(&self) -> Result<(), SandboxUnavailable> {
        self.program
            .is_file()
            .then_some(())
            .ok_or(SandboxUnavailable::NotInstalled)
    }

    fn accepts(&self, _request: &SandboxRunRequest) -> Result<(), SandboxUnavailable> {
        Ok(())
    }

    fn mode_available(&self, mode: Mode) -> bool {
        match mode {
            Mode::Unelevated => true,
            Mode::Elevated => setup_is_complete(&self.state_directory),
        }
    }

    fn run(&self, request: Arc<SandboxRunRequest>) -> StartFuture<'_> {
        Box::pin(async move {
            let mode = effective_mode(self, &request);
            let json = build_request(&request, &RequestContext { mode })
                .map_err(|error| start_error("building the request", format!("{error:?}")))?;
            let body = serde_json::to_vec(&json)
                .map_err(|error| start_error("encoding the request", error))?;
            let mut child = tokio::process::Command::new(&self.program)
                .arg("--state-dir")
                .arg(&self.state_directory)
                .arg("run")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .map_err(|error| start_error("starting WinRestrictedSandbox", error))?;
            let mut stdin = child
                .stdin
                .take()
                .ok_or_else(|| start_error("starting WinRestrictedSandbox", "stdin is not piped"))?;
            let feed = tokio::spawn(async move {
                let written = stdin.write_all(&body).await;
                let closed = stdin.shutdown().await;
                written.and(closed)
            });
            let stdout = tokio::spawn(read_all(child.stdout.take()));
            let stderr = tokio::spawn(read_all(child.stderr.take()));
            let deadline = request.timeout.map(|timeout| Instant::now() + timeout);
            let end = wait_for(&mut child, deadline, &request.cancellation).await;
            let _ = feed.await;
            let stdout = stdout.await.unwrap_or_default();
            let stderr = stderr.await.unwrap_or_default();
            let (timed_out_by_caller, cancelled) = match end {
                WaitEnd::TimedOut => (true, false),
                WaitEnd::Cancelled => (false, true),
                WaitEnd::Exited(code) => {
                    return classify(code, stdout, stderr);
                }
            };
            Ok(Box::new(Finished(outcome(RunResult {
                exit_code: None,
                stdout,
                stderr,
                end_record: None,
                timed_out_by_caller,
                cancelled,
            }))) as Box<dyn SandboxProcess>)
        })
    }
}

/// Decide what an exited sandbox process means: the command ran, or it never did.
fn classify(
    code: Option<i32>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
) -> Result<Box<dyn SandboxProcess>, SandboxStartError> {
    let split = split_stdout(&stdout);
    match code {
        Some(EXIT_REJECTED) => Err(SandboxStartError::Rejected(
            "WinRestrictedSandbox rejected the request".into(),
        )),
        Some(EXIT_NOT_FOUND) => Err(start_error(
            "starting the command",
            "WinRestrictedSandbox could not find the program",
        )),
        // 125 with no run-end record is a failure before the command started.
        Some(EXIT_SANDBOX_ERROR) if split.end_record.is_none() => Err(start_error(
            "starting the command",
            "WinRestrictedSandbox failed before the command started",
        )),
        _ => Ok(Box::new(Finished(outcome(RunResult {
            exit_code: code,
            stdout: split.command_output,
            stderr,
            end_record: split.end_record,
            timed_out_by_caller: false,
            cancelled: false,
        }))) as Box<dyn SandboxProcess>),
    }
}