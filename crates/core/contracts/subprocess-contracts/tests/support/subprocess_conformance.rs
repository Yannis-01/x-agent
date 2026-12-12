//! Canonical SubprocessExecutor provider checks. Providers supply platform fixtures.

use core_contracts::CancellationToken;
use std::{ffi::OsString, path::PathBuf, time::Duration};
use subprocess_contracts::{
    SubprocessEnvironment, SubprocessError, SubprocessExecutor, SubprocessOutputMode,
    SubprocessSpec, SubprocessStdin,
};

#[derive(Clone, Debug)]
pub struct Fixture {
    pub lookup: OsString,
    pub program: PathBuf,
    pub cwd: PathBuf,
    pub output_args: Vec<OsString>,
    pub output_fragment: Vec<u8>,
    pub failure_args: Vec<OsString>,
    pub failure_code: i32,
    pub long_running_args: Vec<OsString>,
}

fn spec(fixture: &Fixture, args: Vec<OsString>) -> SubprocessSpec {
    SubprocessSpec {
        program: fixture.program.clone(),
        args,
        cwd: fixture.cwd.clone(),
        env: SubprocessEnvironment::new(),
        stdin: SubprocessStdin::Ignore,
        stdout: SubprocessOutputMode::Capture { max_bytes: 4096 },
        stderr: SubprocessOutputMode::Capture { max_bytes: 4096 },
        merge_output: false,
        termination_grace: Duration::from_millis(100),
        cancellation: CancellationToken::new(),
        on_output: None,
    }
}

pub async fn run(executor: &dyn SubprocessExecutor, fixture: &Fixture) {
    let cancelled = spec(fixture, fixture.output_args.clone());
    cancelled.cancellation.cancel();
    assert!(matches!(
        executor.spawn(cancelled),
        Err(SubprocessError::Cancelled)
    ));

    let resolved = executor
        .resolve_executable(&fixture.lookup, &SubprocessEnvironment::new())
        .await
        .unwrap();
    assert_eq!(resolved, fixture.program);

    let output = executor
        .spawn(spec(fixture, fixture.output_args.clone()))
        .unwrap();
    let first = output.wait().await.unwrap();
    let second = output.wait().await.unwrap();
    assert_eq!(first, second, "wait must be idempotent");
    assert_eq!(first.exit_code, Some(0));
    assert!(
        first
            .stdout
            .bytes
            .windows(fixture.output_fragment.len())
            .any(|window| window == fixture.output_fragment)
    );

    const CAPTURE_LIMIT: usize = 5;
    assert!(first.stdout.bytes.len() > CAPTURE_LIMIT);
    assert!(!first.stdout.truncated);
    let mut limited_spec = spec(fixture, fixture.output_args.clone());
    limited_spec.stdout = SubprocessOutputMode::Capture {
        max_bytes: CAPTURE_LIMIT,
    };
    let limited = executor.spawn(limited_spec).unwrap().wait().await.unwrap();
    assert_eq!(limited.stdout.total_bytes, first.stdout.total_bytes);
    assert!(limited.stdout.truncated);
    assert_eq!(
        limited.stdout.bytes,
        first.stdout.bytes[first.stdout.bytes.len() - CAPTURE_LIMIT..],
        "truncated capture must retain the newest tail"
    );

    let failed = executor
        .spawn(spec(fixture, fixture.failure_args.clone()))
        .unwrap()
        .wait()
        .await
        .unwrap();
    assert_eq!(failed.exit_code, Some(fixture.failure_code));

    let running = executor
        .spawn(spec(fixture, fixture.long_running_args.clone()))
        .unwrap();
    running.terminate().await.unwrap();
    running.terminate().await.unwrap();
    let _ = running.wait().await.unwrap();
}
