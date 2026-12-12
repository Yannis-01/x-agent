//! The HyperShell backend: a resident daemon that takes one job per command.
//!
//! HyperShell grants only what its registered policy lists, and a job can only
//! narrow that. A command's working directory must be inside the registered
//! policy's workspace, so each working directory gets its own registration.
//! Narrowing the policy per call (network, extra readable roots) waits for
//! HyperShell to support it.

use super::{SandboxBackend, StartFuture, start_error};
use crate::{
    daemon::{HypershellDaemon, PolicySession},
    executor::{HypershellExecutor, JobHandle},
    protocol::{JobFilesystem, JobRestrictions},
};
use core_contracts::CancellationToken;
use sandbox_execution_contracts::{
    EndReason, Implementation, SandboxProcess, SandboxRunOutcome, SandboxRunRequest,
    SandboxStartError, SandboxUnavailable,
};
use std::{
    collections::HashMap,
    future::Future,
    path::PathBuf,
    pin::Pin,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use subprocess_contracts::{
    SubprocessHandle, SubprocessOutputMode, SubprocessSpec, SubprocessStdin,
};

/// A job the daemon accepted.
pub struct HyperShellProcess {
    handle: Arc<JobHandle>,
    deadline: Option<Instant>,
    cancellation: CancellationToken,
}

impl SandboxProcess for HyperShellProcess {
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

impl HyperShellProcess {
    /// Wait for the job; `stop` ends it first. Either way the job is gone when
    /// this resolves.
    async fn finish(&self, stop: bool) -> Result<SandboxRunOutcome, SandboxStartError> {
        {
            let waiting = self.handle.wait();
            tokio::pin!(waiting);
            let (result, timed_out, cancelled) = if stop {
                let _ = self.handle.terminate().await;
                (waiting.await, false, true)
            } else {
                tokio::select! {
                    biased;
                    result = &mut waiting => (result, false, false),
                    _ = cancelled(&self.cancellation) => {
                        let _ = self.handle.terminate().await;
                        (waiting.await, false, true)
                    }
                    _ = expired(self.deadline) => {
                        let _ = self.handle.terminate().await;
                        (waiting.await, true, false)
                    }
                }
            };
            let result =
                result.map_err(|error| start_error("waiting for the HyperShell job", error))?;
            let summary = self.handle.summary();
            let reported = summary
                .as_ref()
                .and_then(|summary| summary.reason.as_deref())
                .and_then(|reason| match reason {
                    "exited" => Some(EndReason::Exited),
                    "timeout" => Some(EndReason::Timeout),
                    "output_limit" => Some(EndReason::OutputLimit),
                    other => Some(EndReason::SandboxError(other.to_owned())),
                });
            Ok(SandboxRunOutcome {
                exit_code: result.exit_code,
                stdout: result.stdout.bytes,
                stderr: result.stderr.bytes,
                truncated: result.stdout.truncated || result.stderr.truncated,
                timed_out,
                cancelled,
                end_reason: if timed_out {
                    Some(EndReason::Timeout)
                } else if cancelled {
                    None
                } else {
                    reported.or(Some(EndReason::Exited))
                },
                elapsed_ms: None,
                reaped: summary.and_then(|summary| summary.reaped),
                job_id: None,
            })
        }
    }
}

async fn cancelled(cancellation: &CancellationToken) {
    while !cancellation.is_cancelled() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn expired(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)).await,
        None => std::future::pending().await,
    }
}

/// The HyperShell program behind the common backend interface.
pub struct HyperShellBackend {
    daemon: Option<(Arc<HypershellDaemon>, u64)>,
    /// The registered policy of each working directory that has run a command.
    sessions: Mutex<HashMap<PathBuf, PolicySession>>,
}

impl HyperShellBackend {
    /// A backend for a daemon that is not running; it reports itself missing.
    pub fn not_running() -> Self {
        Self {
            daemon: None,
            sessions: Mutex::new(HashMap::new()),
        }
    }

    /// A backend over a running daemon. `poll_timeout_ms` bounds one poll.
    pub fn running(daemon: Arc<HypershellDaemon>, poll_timeout_ms: u64) -> Self {
        Self {
            daemon: Some((daemon, poll_timeout_ms)),
            sessions: Mutex::new(HashMap::new()),
        }
    }

    async fn session_for(
        &self,
        daemon: &HypershellDaemon,
        cwd: &std::path::Path,
    ) -> Result<PolicySession, SandboxStartError> {
        let known = self
            .sessions
            .lock()
            .expect("hypershell policy sessions poisoned")
            .get(cwd)
            .cloned();
        if let Some(session) = known {
            return Ok(session);
        }
        let session = daemon
            .register_policy(cwd)
            .await
            .map_err(|error| start_error("registering the HyperShell policy", error))?;
        self.sessions
            .lock()
            .expect("hypershell policy sessions poisoned")
            .insert(cwd.to_path_buf(), session.clone());
        Ok(session)
    }
}

/// The restrictions HyperShell can narrow per job: denied reads become
/// directory denials, which also hide the directory from writes.
fn job_restrictions(request: &SandboxRunRequest) -> Option<JobRestrictions> {
    let deny = request
        .restrictions
        .filesystem
        .deny_read
        .iter()
        .filter_map(|path| path.to_str().map(str::to_owned))
        .collect::<Vec<_>>();
    (!deny.is_empty()).then(|| JobRestrictions {
        filesystem: JobFilesystem {
            deny,
            ..JobFilesystem::default()
        },
    })
}

impl SandboxBackend for HyperShellBackend {
    fn implementation(&self) -> Implementation {
        Implementation::HyperShell
    }

    fn installed(&self) -> Result<(), SandboxUnavailable> {
        self.daemon
            .as_ref()
            .map(|_| ())
            .ok_or(SandboxUnavailable::StartFailed)
    }

    fn accepts(&self, request: &SandboxRunRequest) -> Result<(), SandboxUnavailable> {
        // HyperShell on Windows runs an offline policy only.
        if cfg!(windows) && !request.restrictions.network.blocked {
            return Err(SandboxUnavailable::UnsupportedSystem);
        }
        Ok(())
    }

    fn run(&self, request: Arc<SandboxRunRequest>) -> StartFuture<'_> {
        Box::pin(async move {
            let (daemon, poll_timeout_ms) = self
                .daemon
                .as_ref()
                .ok_or_else(|| start_error("starting HyperShell", "it is not running"))?;
            let session = self.session_for(daemon, &request.cwd).await?;
            let mut argv = request.argv.iter().cloned();
            let program = argv
                .next()
                .map(PathBuf::from)
                .ok_or_else(|| start_error("starting HyperShell", "argv names no program"))?;
            let capture = usize::try_from(request.max_output_bytes)
                .unwrap_or(usize::MAX)
                .max(1);
            // A background command has no time limit; its owner stops it.
            let deadline = (!request.background)
                .then(|| request.timeout.map(|timeout| Instant::now() + timeout))
                .flatten();
            let cancellation = request.cancellation.clone();
            let executor = HypershellExecutor::new(Arc::clone(daemon), *poll_timeout_ms);
            let handle = executor
                .spawn_in(
                    session,
                    SubprocessSpec {
                        program,
                        args: argv.collect(),
                        cwd: request.cwd.clone(),
                        env: request.env.clone(),
                        stdin: match request.stdin.clone() {
                            Some(bytes) => SubprocessStdin::Bytes(bytes),
                            None => SubprocessStdin::Ignore,
                        },
                        stdout: SubprocessOutputMode::Capture { max_bytes: capture },
                        stderr: SubprocessOutputMode::Capture { max_bytes: capture },
                        merge_output: false,
                        termination_grace: Duration::from_secs(2),
                        cancellation: cancellation.clone(),
                        on_output: None,
                    },
                    job_restrictions(&request),
                )
                .map_err(|error| start_error("submitting the HyperShell job", error))?;
            Ok(Box::new(HyperShellProcess {
                handle,
                deadline,
                cancellation,
            }) as Box<dyn SandboxProcess>)
        })
    }
}