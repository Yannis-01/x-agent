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
use result::{
    EXIT_MODE_UNAVAILABLE, EXIT_NOT_FOUND, EXIT_REJECTED, RunResult, outcome, split_stdout,
};
use sandbox_execution_contracts::{
    Implementation, Mode, SandboxProcess, SandboxRunOutcome, SandboxRunRequest, SandboxStartError,
    SandboxUnavailable,
};
use std::{
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    process::Stdio,
    sync::Arc,
    time::Instant,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    sync::Mutex,
};

/// Exit code for a sandbox failure or an output overrun.
const EXIT_SANDBOX_ERROR: i32 = 125;
/// The WinRestrictedSandbox program behind the common backend interface.
pub struct WinRestrictedBackend {
    program: PathBuf,
    state_directory: PathBuf,
    /// Whether the machine has the administrator-installed sandbox service.
    service_installed: bool,
}

impl WinRestrictedBackend {
    /// `program` is `wrsb.exe`; `state_directory` is where it keeps run records.
    pub fn new(program: PathBuf, state_directory: PathBuf) -> Self {
        Self {
            program,
            state_directory,
            service_installed: service_is_registered(),
        }
    }
}

/// Elevated needs the sandbox accounts of the calling user. The first
/// Elevated run creates them through the sandbox service, which leaves a
/// marker and the users file in the state directory.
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

/// The registry key `wrsb service install` writes when it registers the
/// machine-wide sandbox service. Only administrators can change it.
const SERVICE_RECORD: &str = r"SOFTWARE\WinRestrictedSandbox\StandaloneService";

/// Whether the sandbox service is registered on this machine.
fn service_is_registered() -> bool {
    #[cfg(windows)]
    {
        winreg::RegKey::predef(winreg::enums::HKEY_LOCAL_MACHINE)
            .open_subkey_with_flags(SERVICE_RECORD, winreg::enums::KEY_READ)
            .is_ok()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// How the wait for the sandbox process ended.
enum WaitEnd {
    Exited(Option<i32>),
    TimedOut,
    Cancelled,
}

/// A run the sandbox program owns until it ends. Waiting and terminating
/// both settle it once; later calls return the same result.
struct WinRestrictedProcess {
    child: Mutex<Option<tokio::process::Child>>,
    output: Mutex<Option<Readers>>,
    /// `None` for a command with no time limit, which its owner stops.
    deadline: Option<Instant>,
    cancellation: core_contracts::CancellationToken,
    settled: Mutex<Option<Result<SandboxRunOutcome, SandboxStartError>>>,
}

/// Tasks that collect the program's output; taken when the run ends.
struct Readers {
    stdout: tokio::task::JoinHandle<Vec<u8>>,
    stderr: tokio::task::JoinHandle<Vec<u8>>,
}

impl WinRestrictedProcess {
    /// Wait for the program, ending it when the deadline or cancellation arrives.
    async fn wait_end(&self) -> WaitEnd {
        let mut child = self.child.lock().await;
        let Some(child) = child.as_mut() else {
            return WaitEnd::Exited(None);
        };
        // The borrow of the program ends with this block, so it can be
        // killed after it.
        let status = {
            let waiting = child.wait();
            tokio::pin!(waiting);
            loop {
                tokio::select! {
                    biased;
                    status = &mut waiting => break Some(status),
                    _ = tokio::time::sleep(std::time::Duration::from_millis(10)) => {
                        if self.cancellation.is_cancelled()
                            || self.deadline.is_some_and(|deadline| Instant::now() >= deadline)
                        {
                            break None;
                        }
                    }
                }
            }
        };
        match status {
            Some(status) => WaitEnd::Exited(status.ok().and_then(|status| status.code())),
            None => {
                let _ = child.kill().await;
                if self.cancellation.is_cancelled() {
                    WaitEnd::Cancelled
                } else {
                    WaitEnd::TimedOut
                }
            }
        }
    }

    /// Stop the program. Killing it ends the command's whole process tree
    /// through the sandbox's job object.
    async fn kill_end(&self) -> WaitEnd {
        let mut child = self.child.lock().await;
        if let Some(child) = child.as_mut() {
            let _ = child.kill().await;
        }
        WaitEnd::Cancelled
    }

    /// Collect the output of an ended run and record the outcome.
    async fn settle(&self, end: WaitEnd) -> Result<SandboxRunOutcome, SandboxStartError> {
        let (stdout, stderr) = match self.output.lock().await.take() {
            Some(readers) => (
                readers.stdout.await.unwrap_or_default(),
                readers.stderr.await.unwrap_or_default(),
            ),
            None => (Vec::new(), Vec::new()),
        };
        match end {
            WaitEnd::Exited(code) => classify(code, stdout, stderr),
            WaitEnd::TimedOut => Ok(outcome(RunResult {
                exit_code: None,
                stdout,
                stderr,
                end_record: None,
                timed_out_by_caller: true,
                cancelled: false,
            })),
            WaitEnd::Cancelled => Ok(outcome(RunResult {
                exit_code: None,
                stdout,
                stderr,
                end_record: None,
                timed_out_by_caller: false,
                cancelled: true,
            })),
        }
    }

    async fn finish(&self, stop: bool) -> Result<SandboxRunOutcome, SandboxStartError> {
        if let Some(settled) = self.settled.lock().await.clone() {
            return settled;
        }
        let end = if stop {
            self.kill_end().await
        } else {
            self.wait_end().await
        };
        let settled = self.settle(end).await;
        *self.settled.lock().await = Some(settled.clone());
        settled
    }
}

impl SandboxProcess for WinRestrictedProcess {
    fn wait(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<SandboxRunOutcome, SandboxStartError>> + Send + '_>>
    {
        Box::pin(async move { self.finish(false).await })
    }

    fn terminate(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<SandboxRunOutcome, SandboxStartError>> + Send + '_>>
    {
        Box::pin(async move { self.finish(true).await })
    }
}

async fn read_all<R: AsyncRead + Unpin>(reader: Option<R>) -> Vec<u8> {
    let mut bytes = Vec::new();
    if let Some(mut reader) = reader {
        let _ = reader.read_to_end(&mut bytes).await;
    }
    bytes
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
            Mode::Elevated => setup_is_complete(&self.state_directory) || self.service_installed,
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
                // The request goes in through standard input, so the program
                // must not read a command from its own arguments.
                .arg("--request")
                .arg("-")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .map_err(|error| start_error("starting WinRestrictedSandbox", error))?;
            let stdin = child.stdin.take();
            let stdout = child.stdout.take();
            let stderr = child.stderr.take();
            let Some(mut stdin) = stdin else {
                return Err(start_error(
                    "starting WinRestrictedSandbox",
                    "stdin is not piped",
                ));
            };
            // The request is written from a task so a large body cannot block
            // the reading of output.
            tokio::spawn(async move {
                let written = stdin.write_all(&body).await;
                let closed = stdin.shutdown().await;
                written.and(closed)
            });
            let readers = Readers {
                stdout: tokio::spawn(read_all(stdout)),
                stderr: tokio::spawn(read_all(stderr)),
            };
            // A failure before the command starts is reported by `wait` as
            // soon as the program has read the request and exited. The event
            // listener awaits that result, so a Bash command whose Elevated
            // mode turns out to be unavailable still reaches the fallback.
            // A background command has no time limit; its owner stops it.
            let deadline = (!request.background)
                .then(|| request.timeout.map(|timeout| Instant::now() + timeout))
                .flatten();
            Ok(Box::new(WinRestrictedProcess {
                child: Mutex::new(Some(child)),
                output: Mutex::new(Some(readers)),
                deadline,
                cancellation: request.cancellation.clone(),
                settled: Mutex::new(None),
            }) as Box<dyn SandboxProcess>)
        })
    }
}

/// Decide what an exited sandbox program means: the command ran, or it never did.
fn classify(
    code: Option<i32>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
) -> Result<SandboxRunOutcome, SandboxStartError> {
    let split = split_stdout(&stdout);
    match code {
        Some(EXIT_REJECTED) => Err(SandboxStartError::Rejected(
            "WinRestrictedSandbox rejected the request".into(),
        )),
        Some(EXIT_NOT_FOUND) => Err(start_error(
            "starting the command",
            "WinRestrictedSandbox could not find the program",
        )),
        // The sandbox exits with this code when the request's mode needs the
        // administrator-installed service and it is not set up. The command
        // was never started.
        Some(EXIT_MODE_UNAVAILABLE) if split.end_record.is_none() => {
            Err(SandboxStartError::ModeUnavailable(Mode::Elevated))
        }
        // 125 with no run-end record is a failure before the command started.
        Some(EXIT_SANDBOX_ERROR) if split.end_record.is_none() => Err(start_error(
            "starting the command",
            "WinRestrictedSandbox failed before the command started",
        )),
        _ => Ok(outcome(RunResult {
            exit_code: code,
            stdout: split.command_output,
            stderr,
            end_record: split.end_record,
            timed_out_by_caller: false,
            cancelled: false,
        })),
    }
}

#[cfg(test)]
#[path = "../../tests/unit/backend/wrsb/mod.rs"]
mod tests;
