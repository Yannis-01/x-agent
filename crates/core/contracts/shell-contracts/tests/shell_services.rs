//! Service-slot checks for the shell port: validation and cancellation run
//! before the backend is reached.
use core_contracts::CancellationToken;
use shell_contracts::*;
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

struct RecordingExecutor {
    calls: Arc<AtomicUsize>,
}

impl ShellExecutor for RecordingExecutor {
    fn execute(&self, _request: ShellRequest) -> ShellFuture<'_> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        Box::pin(async {
            Ok(ShellOutcome {
                exit_code: Some(0),
                signal: None,
                stdout: String::new(),
                stderr: String::new(),
                truncated: false,
                timed_out: false,
                cancelled: false,
                execution: Default::default(),
            })
        })
    }
}

fn request(cancellation: CancellationToken) -> ShellRequest {
    ShellRequest {
        kind: ShellKind::Bash,
        script: "echo ok".into(),
        origin: Default::default(),
        cwd: std::env::current_dir().unwrap(),
        env: BTreeMap::new(),
        timeout: None,
        output_limit_bytes: 1024,
        output_file: None,
        on_output: None,
        cancellation,
    }
}

#[test]
fn service_name_is_stable() {
    use cordis_rs::Service;
    assert_eq!(ShellExecutorService::NAME, "codeagent.shell.executor");
}

#[tokio::test]
async fn service_forwards_a_valid_request_to_the_backend() {
    let calls = Arc::new(AtomicUsize::new(0));
    let service = ShellExecutorService::new(RecordingExecutor {
        calls: calls.clone(),
    });
    let outcome = service
        .execute(request(CancellationToken::default()))
        .await
        .unwrap();
    assert_eq!(outcome.exit_code, Some(0));
    assert_eq!(calls.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn service_rejects_a_relative_cwd_without_calling_the_backend() {
    let calls = Arc::new(AtomicUsize::new(0));
    let service = ShellExecutorService::new(RecordingExecutor {
        calls: calls.clone(),
    });
    let mut invalid = request(CancellationToken::default());
    invalid.cwd = PathBuf::from("relative");
    let error = service.execute(invalid).await.unwrap_err();
    assert!(matches!(error, ShellError::InvalidRequest { .. }));
    assert_eq!(calls.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn service_rejects_an_already_cancelled_request_without_calling_the_backend() {
    let calls = Arc::new(AtomicUsize::new(0));
    let service = ShellExecutorService::new(RecordingExecutor {
        calls: calls.clone(),
    });
    let cancellation = CancellationToken::default();
    cancellation.cancel();
    let error = service.execute(request(cancellation)).await.unwrap_err();
    assert!(matches!(error, ShellError::Cancelled));
    assert_eq!(calls.load(Ordering::Relaxed), 0);
}

#[test]
fn request_validation_rejects_a_non_positive_output_limit() {
    let mut invalid = request(CancellationToken::default());
    invalid.output_limit_bytes = 0;
    assert!(matches!(
        invalid.validate(),
        Err(ShellError::InvalidRequest { .. })
    ));
}
