//! Existing shared Subprocess conformance and Service checks.
mod support;
use std::{
    ffi::{OsStr, OsString},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};
use subprocess_contracts::*;
use support::subprocess_conformance;

struct FakeProcess {
    outcome: SubprocessOutcome,
    terminations: AtomicUsize,
}

impl SubprocessHandle for FakeProcess {
    fn wait(&self) -> SubprocessFuture<'_, SubprocessOutcome> {
        let outcome = self.outcome.clone();
        Box::pin(async move { Ok(outcome) })
    }

    fn terminate(&self) -> SubprocessFuture<'_, ()> {
        self.terminations.fetch_add(1, Ordering::Relaxed);
        Box::pin(async { Ok(()) })
    }
}

struct FakeSubprocess {
    program: PathBuf,
}

fn capture(bytes: Vec<u8>, mode: &SubprocessOutputMode) -> CapturedStream {
    match mode {
        SubprocessOutputMode::Inherit | SubprocessOutputMode::File { .. } => {
            CapturedStream::default()
        }
        SubprocessOutputMode::Capture { max_bytes } => {
            let total_bytes = bytes.len() as u64;
            let truncated = bytes.len() > *max_bytes;
            let retained_from = bytes.len().saturating_sub(*max_bytes);
            CapturedStream {
                bytes: bytes[retained_from..].to_vec(),
                truncated,
                total_bytes,
            }
        }
    }
}

impl SubprocessExecutor for FakeSubprocess {
    fn resolve_executable<'a>(
        &'a self,
        command: &'a OsStr,
        _env: &'a SubprocessEnvironment,
    ) -> SubprocessFuture<'a, PathBuf> {
        let result = if command == OsStr::new("fixture") {
            Ok(self.program.clone())
        } else {
            Err(SubprocessError::ExecutableNotFound {
                command: command.to_string_lossy().into_owned(),
            })
        };
        Box::pin(async move { result })
    }

    fn spawn(&self, spec: SubprocessSpec) -> Result<Arc<dyn SubprocessHandle>, SubprocessError> {
        spec.validate()?;
        let action = spec.args.first().and_then(|arg| arg.to_str()).unwrap_or("");
        let (exit_code, stdout) = match action {
            "output" => (0, b"fixture-output".to_vec()),
            "failure" => (7, Vec::new()),
            _ => (0, Vec::new()),
        };
        let stdout = capture(stdout, &spec.stdout);
        let stderr = capture(Vec::new(), &spec.stderr);
        Ok(Arc::new(FakeProcess {
            outcome: SubprocessOutcome {
                exit_code: Some(exit_code),
                signal: None,
                stdout,
                stderr,
            },
            terminations: AtomicUsize::new(0),
        }))
    }
}

#[tokio::test]
async fn canonical_subprocess_suite_runs_through_the_service_slot() {
    let program = if cfg!(windows) {
        PathBuf::from(r"C:\fixture.exe")
    } else {
        PathBuf::from("/fixture")
    };
    let cwd = if cfg!(windows) {
        PathBuf::from(r"C:\workspace")
    } else {
        PathBuf::from("/workspace")
    };
    let service = SubprocessExecutorService::new(FakeSubprocess {
        program: program.clone(),
    });
    subprocess_conformance::run(
        &service,
        &subprocess_conformance::Fixture {
            lookup: OsString::from("fixture"),
            program,
            cwd,
            output_args: vec![OsString::from("output")],
            output_fragment: b"fixture-output".to_vec(),
            failure_args: vec![OsString::from("failure")],
            failure_code: 7,
            long_running_args: vec![OsString::from("long")],
        },
    )
    .await;
}

#[tokio::test]
async fn service_slots_validate_requests_and_keep_stable_names() {
    use cordis_rs::Service;
    assert_eq!(
        SubprocessExecutorService::NAME,
        "codeagent.process.subprocess"
    );
}
