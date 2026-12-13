use codeagent_plugin_local_subprocess_executor::{
    LocalSubprocessHost, LocalSubprocessHostConfig, LocalSubprocessHostPhase,
    LocalSubprocessRangePhase, LocalSubprocessShutdownError,
};
use core_contracts::CancellationToken;
use std::{
    num::NonZeroUsize,
    path::{Path, PathBuf},
    time::Duration,
};
use subprocess_contracts::{
    SubprocessEnvironment, SubprocessError, SubprocessExecutor, SubprocessOutputMode,
    SubprocessSpec, SubprocessStdin,
};

#[path = "support/host.rs"]
mod host_support;

fn request() -> SubprocessSpec {
    #[cfg(windows)]
    let (program, args) = (
        PathBuf::from(std::env::var_os("COMSPEC").unwrap()),
        vec!["/D".into(), "/C".into(), "ping -n 8 127.0.0.1 >NUL".into()],
    );
    #[cfg(unix)]
    let (program, args) = (
        PathBuf::from("/bin/sh"),
        vec!["-c".into(), "sleep 8".into()],
    );
    SubprocessSpec {
        program,
        args,
        cwd: std::env::current_dir().unwrap(),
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
fn marker_request(path: &Path) -> SubprocessSpec {
    let mut spec = request();
    spec.program = std::env::current_exe().unwrap();
    spec.args = vec![
        "--exact".into(),
        "marker_fixture".into(),
        "--nocapture".into(),
    ];
    spec.env.insert(
        "CODEAGENT_HOST_MARKER".into(),
        Some(path.as_os_str().to_os_string()),
    );
    spec
}

#[tokio::test]
async fn empty_shutdown_closes_admission_and_invalid_timeout_has_no_side_effect() {
    let host = host_support::host(1);
    assert!(matches!(
        host.shutdown(Duration::MAX).await,
        Err(LocalSubprocessShutdownError::InvalidTimeout)
    ));
    assert_eq!(host.snapshot().phase, LocalSubprocessHostPhase::Open);
    let report = host.shutdown(Duration::ZERO).await.unwrap();
    assert!(report.all_released);
    assert_eq!(report.snapshot.phase, LocalSubprocessHostPhase::Closed);
    assert!(matches!(
        host.executor().spawn(request()),
        Err(SubprocessError::Unavailable)
    ));
}

#[test]
fn host_rejects_unrepresentable_or_zero_confirmation_budgets() {
    for (retirement, confirmation) in [
        (Duration::MAX, Duration::from_secs(1)),
        (Duration::from_secs(1), Duration::MAX),
        (Duration::from_secs(1), Duration::ZERO),
    ] {
        assert!(matches!(
            LocalSubprocessHost::new(LocalSubprocessHostConfig {
                capacity: NonZeroUsize::new(1).unwrap(),
                retirement_observation_timeout: retirement,
                post_kill_confirmation_timeout: confirmation,
            }),
            Err(SubprocessError::InvalidSpec { .. })
        ));
    }
}
#[test]
fn marker_fixture() {
    if let Some(path) = std::env::var_os("CODEAGENT_HOST_MARKER") {
        std::fs::write(path, b"created").unwrap();
    }
}
#[test]
fn stubborn_fixture() {
    let Some(path) = std::env::var_os("CODEAGENT_HOST_READY") else {
        return;
    };
    #[cfg(unix)]
    // SAFETY: only this isolated fixture process changes its signal disposition.
    unsafe {
        libc::signal(libc::SIGTERM, libc::SIG_IGN);
    }
    std::fs::write(path, std::process::id().to_string()).unwrap();
    std::thread::sleep(Duration::from_secs(8));
}

#[tokio::test]
async fn all_views_share_pre_spawn_capacity_and_only_release_proof_returns_a_slot() {
    let host = host_support::host(1);
    let first = host.executor();
    let second = host.executor();
    let directory = tempfile::tempdir().unwrap();
    let marker = directory.path().join("marker");
    let running = first.spawn(request()).unwrap();
    assert_eq!(host.snapshot().occupied, 1);
    assert!(matches!(
        second.spawn(marker_request(&marker)),
        Err(SubprocessError::Unavailable)
    ));
    assert!(!marker.exists());
    running.terminate().await.unwrap();
    assert_eq!(host.snapshot().occupied, 0);
    assert!(
        !marker.exists(),
        "rejected spawn must not create a deferred child"
    );
    second
        .spawn(marker_request(&marker))
        .unwrap()
        .wait()
        .await
        .unwrap();
    assert!(marker.exists());
    assert_eq!(host.snapshot().occupied, 0);
    assert_eq!(host.snapshot().released_total, 2);
}

#[tokio::test]
async fn failure_before_child_creation_returns_the_reserved_slot() {
    let host = host_support::host(1);
    let view = host.executor();
    let directory = tempfile::tempdir().unwrap();
    let marker = directory.path().join("marker");
    let mut missing = marker_request(&marker);
    missing.program = directory.path().join("missing-executable");
    assert!(matches!(
        view.spawn(missing),
        Err(SubprocessError::ExecutableNotFound { .. })
    ));
    assert_eq!(host.snapshot().occupied, 0);
    view.spawn(marker_request(&marker))
        .unwrap()
        .wait()
        .await
        .unwrap();
    assert!(marker.exists());
    assert_eq!(host.snapshot().released_total, 2);
}

#[tokio::test]
async fn released_stdin_error_does_not_permanently_occupy_capacity() {
    let host = host_support::host(1);
    let mut spec = request();
    #[cfg(windows)]
    {
        spec.args = vec!["/D".into(), "/C".into(), "exit 0".into()];
    }
    #[cfg(unix)]
    {
        spec.args = vec!["-c".into(), "exec 0<&-; exit 0".into()];
    }
    spec.stdin = SubprocessStdin::Bytes(vec![0xA5; 16 * 1024 * 1024]);
    let result = host.executor().spawn(spec).unwrap().wait().await;
    assert!(matches!(result, Err(SubprocessError::Wait { .. })));
    assert_eq!(host.snapshot().occupied, 0);
    let directory = tempfile::tempdir().unwrap();
    let marker = directory.path().join("marker");
    host.executor()
        .spawn(marker_request(&marker))
        .unwrap()
        .wait()
        .await
        .unwrap();
    assert!(marker.exists());
}

#[tokio::test]
async fn dropping_owner_closes_weak_views_and_retains_failure_diagnostics() {
    let host = host_support::host(1);
    let view = host.executor();
    let observer = host.observer();
    let directory = tempfile::tempdir().unwrap();
    let ready = directory.path().join("ready");
    let mut spec = request();
    spec.program = std::env::current_exe().unwrap();
    spec.args = vec![
        "--exact".into(),
        "stubborn_fixture".into(),
        "--nocapture".into(),
    ];
    spec.env.insert(
        "CODEAGENT_HOST_READY".into(),
        Some(ready.clone().into_os_string()),
    );
    let handle = view.spawn(spec).unwrap();
    wait_ready(&ready).await;
    #[cfg(windows)]
    let process = observe_process(&ready);
    drop(host);
    assert!(matches!(
        view.spawn(request()),
        Err(SubprocessError::Unavailable)
    ));
    assert!(
        tokio::time::timeout(Duration::from_secs(1), handle.wait())
            .await
            .unwrap()
            .is_err()
    );
    let snapshot = observer.snapshot();
    assert_eq!(snapshot.phase, LocalSubprocessHostPhase::OwnerDropped);
    assert_eq!(snapshot.occupied, 1);
    assert_eq!(
        snapshot.ranges[0].phase,
        LocalSubprocessRangePhase::Unconfirmed
    );
    assert!(snapshot.cleanup_failure_count > 0);
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        // SAFETY: the observer retained this fixture's SYNCHRONIZE identity.
        assert_eq!(
            unsafe {
                windows_sys::Win32::System::Threading::WaitForSingleObject(
                    process.as_raw_handle(),
                    1000,
                )
            },
            0
        );
    }
}

#[tokio::test]
async fn shutdown_observation_deadline_does_not_shorten_the_requested_grace() {
    codeagent_environment_host::ensure_test_host();
    let host = LocalSubprocessHost::new(LocalSubprocessHostConfig {
        capacity: NonZeroUsize::new(1).unwrap(),
        retirement_observation_timeout: Duration::from_millis(20),
        post_kill_confirmation_timeout: Duration::from_secs(1),
    })
    .unwrap();
    let directory = tempfile::tempdir().unwrap();
    let ready = directory.path().join("ready");
    let mut spec = request();
    spec.program = std::env::current_exe().unwrap();
    spec.args = vec![
        "--exact".into(),
        "stubborn_fixture".into(),
        "--nocapture".into(),
    ];
    spec.env.insert(
        "CODEAGENT_HOST_READY".into(),
        Some(ready.clone().into_os_string()),
    );
    spec.termination_grace = Duration::from_millis(800);
    let running = host.executor().spawn(spec).unwrap();
    wait_ready(&ready).await;
    let started = std::time::Instant::now();
    let result = host.shutdown(Duration::from_millis(20)).await;
    assert!(matches!(
        result,
        Err(LocalSubprocessShutdownError::Failed(_))
    ));
    assert!(started.elapsed() < Duration::from_millis(500));
    assert_eq!(host.snapshot().occupied, 1);
    assert!(
        tokio::time::timeout(Duration::from_millis(100), running.wait())
            .await
            .is_err(),
        "observation timeout must not force the process before its grace"
    );
    tokio::time::timeout(Duration::from_secs(4), running.wait())
        .await
        .unwrap()
        .unwrap();
    let report = host.shutdown(Duration::from_secs(1)).await.unwrap();
    assert!(report.all_released);
    assert_eq!(report.snapshot.occupied, 0);
}

#[test]
fn runtime_shutdown_retains_the_host_slot_and_settles_callers_as_unconfirmed() {
    let host = host_support::host(1);
    let view = host.executor();
    let directory = tempfile::tempdir().unwrap();
    let ready = directory.path().join("ready");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let handle = runtime.block_on(async {
        let mut spec = request();
        spec.program = std::env::current_exe().unwrap();
        spec.args = vec![
            "--exact".into(),
            "stubborn_fixture".into(),
            "--nocapture".into(),
        ];
        spec.env.insert(
            "CODEAGENT_HOST_READY".into(),
            Some(ready.clone().into_os_string()),
        );
        let handle = view.spawn(spec).unwrap();
        wait_ready(&ready).await;
        handle
    });
    #[cfg(windows)]
    let process = observe_process(&ready);
    drop(runtime);
    assert_eq!(host.snapshot().occupied, 1);
    assert_eq!(
        host.snapshot().ranges[0].phase,
        LocalSubprocessRangePhase::Unconfirmed
    );
    let observer_runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    observer_runtime.block_on(async {
        assert!(
            tokio::time::timeout(Duration::from_secs(1), handle.wait())
                .await
                .unwrap()
                .is_err()
        );
        assert!(matches!(
            view.spawn(request()),
            Err(SubprocessError::Unavailable)
        ));
        assert!(host.shutdown(Duration::from_millis(20)).await.is_err());
    });
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        // SAFETY: the observer retained only this private fixture identity.
        assert_eq!(
            unsafe {
                windows_sys::Win32::System::Threading::WaitForSingleObject(
                    process.as_raw_handle(),
                    1000,
                )
            },
            0
        );
    }
}

async fn wait_ready(path: &Path) {
    tokio::time::timeout(Duration::from_secs(3), async {
        while !path.is_file() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}
#[cfg(windows)]
fn observe_process(path: &Path) -> std::os::windows::io::OwnedHandle {
    use std::os::windows::io::FromRawHandle;
    let pid = std::fs::read_to_string(path).unwrap().parse().unwrap();
    // SAFETY: only observe the live private fixture identified in its ready file.
    let raw = unsafe {
        windows_sys::Win32::System::Threading::OpenProcess(
            windows_sys::Win32::System::Threading::PROCESS_SYNCHRONIZE,
            0,
            pid,
        )
    };
    assert!(!raw.is_null());
    unsafe { std::os::windows::io::OwnedHandle::from_raw_handle(raw) }
}
