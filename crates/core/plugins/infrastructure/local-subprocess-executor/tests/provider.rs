//! Real-process component tests for the local provider.

#[path = "support/process_range_fixture.rs"]
mod process_range_fixture;

#[path = "../../../../contracts/subprocess-contracts/tests/support/subprocess_conformance.rs"]
mod subprocess_conformance;

#[path = "support/host.rs"]
mod host_support;
use core_contracts::CancellationToken;
use std::{
    ffi::{OsStr, OsString},
    path::PathBuf,
    time::Duration,
};
use subprocess_contracts::{
    SubprocessEnvironment, SubprocessError, SubprocessExecutor, SubprocessOutputMode,
    SubprocessSpec, SubprocessStdin,
};

#[cfg(windows)]
use std::fs;

#[derive(Clone)]
struct Fixture {
    lookup: OsString,
    program: PathBuf,
    cwd: PathBuf,
    output_args: Vec<OsString>,
    output_fragment: Vec<u8>,
    failure_args: Vec<OsString>,
    failure_code: i32,
    long_running_args: Vec<OsString>,
}

fn fixture() -> Fixture {
    let cwd = std::env::current_dir().expect("test cwd");
    #[cfg(windows)]
    {
        Fixture {
            lookup: OsString::from("cmd.exe"),
            program: std::env::var_os("COMSPEC")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(r"C:\Windows\System32\cmd.exe")),
            cwd,
            output_args: vec![OsString::from("/C"), OsString::from("echo alpha-output")],
            output_fragment: b"alpha-output".to_vec(),
            failure_args: vec![OsString::from("/C"), OsString::from("exit 7")],
            failure_code: 7,
            long_running_args: vec![
                OsString::from("/C"),
                OsString::from("ping -n 5 127.0.0.1 >NUL"),
            ],
        }
    }
    #[cfg(not(windows))]
    {
        Fixture {
            lookup: OsString::from("sh"),
            program: PathBuf::from("/bin/sh"),
            cwd,
            output_args: vec![OsString::from("-c"), OsString::from("printf alpha-output")],
            output_fragment: b"alpha-output".to_vec(),
            failure_args: vec![OsString::from("-c"), OsString::from("exit 7")],
            failure_code: 7,
            long_running_args: vec![OsString::from("-c"), OsString::from("sleep 5")],
        }
    }
}

fn spec(fixture: &Fixture, args: Vec<OsString>, cancellation: CancellationToken) -> SubprocessSpec {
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
        cancellation,
        on_output: None,
    }
}

#[tokio::test]
async fn local_provider_runs_the_canonical_production_conformance_suite() {
    let host = host_support::host(64);
    let fixture = fixture();
    let executor = host.executor();
    let canonical = executor
        .resolve_executable(&fixture.lookup, &SubprocessEnvironment::new())
        .await
        .expect("fixture executable resolves");
    assert!(canonical.is_absolute());
    subprocess_conformance::run(
        &executor,
        &subprocess_conformance::Fixture {
            lookup: fixture.lookup,
            program: canonical,
            cwd: fixture.cwd,
            output_args: fixture.output_args,
            output_fragment: fixture.output_fragment,
            failure_args: fixture.failure_args,
            failure_code: fixture.failure_code,
            long_running_args: fixture.long_running_args,
        },
    )
    .await;
}

#[tokio::test]
async fn extreme_termination_grace_cannot_strand_waiters() {
    let host = host_support::host(64);
    let fixture = fixture();
    let mut request = spec(
        &fixture,
        fixture.output_args.clone(),
        CancellationToken::new(),
    );
    request.termination_grace = Duration::MAX;
    let handle = match host.executor().spawn(request) {
        // Rejecting a grace that the platform clock cannot represent is valid,
        // but an accepted process must still publish its terminal result.
        Err(SubprocessError::InvalidSpec { .. }) => return,
        Err(error) => panic!("unexpected spawn error: {error}"),
        Ok(handle) => handle,
    };
    tokio::time::timeout(Duration::from_secs(5), handle.terminate())
        .await
        .expect("accepted grace overflow must not strand terminate/wait")
        .unwrap();
    assert!(handle.wait().await.is_ok());
}

#[tokio::test]
async fn wait_is_idempotent_for_concurrent_callers_and_termination_is_idempotent() {
    let host = host_support::host(64);
    let fixture = fixture();
    let executor = host.executor();
    let handle = executor
        .spawn(spec(
            &fixture,
            fixture.output_args.clone(),
            CancellationToken::new(),
        ))
        .unwrap();
    let first = handle.clone();
    let second = handle.clone();
    let (left, right) = tokio::join!(first.wait(), second.wait());
    assert_eq!(left.unwrap(), right.unwrap());

    let handle = executor
        .spawn(spec(
            &fixture,
            fixture.long_running_args.clone(),
            CancellationToken::new(),
        ))
        .unwrap();
    let (first, second) = tokio::join!(handle.terminate(), handle.terminate());
    assert!(first.is_ok(), "{first:?}");
    assert!(second.is_ok(), "{second:?}");
}

#[tokio::test]
async fn cancellation_terminates_a_running_process_and_wait_returns() {
    let host = host_support::host(64);
    let fixture = fixture();
    let executor = host.executor();
    let cancellation = CancellationToken::new();
    let handle = executor
        .spawn(spec(
            &fixture,
            fixture.long_running_args.clone(),
            cancellation.clone(),
        ))
        .unwrap();
    cancellation.cancel();
    let outcome = tokio::time::timeout(Duration::from_secs(3), handle.wait())
        .await
        .expect("cancellation must not hang")
        .unwrap();
    assert!(outcome.exit_code.is_some() || outcome.signal.is_some());
}

#[tokio::test]
async fn explicit_environment_is_available_without_leaking_unlisted_ambient_state() {
    let host = host_support::host(64);
    let fixture = fixture();
    let executor = host.executor();
    let mut env = SubprocessEnvironment::new();
    env.insert(
        OsString::from("CODEAGENT_PROVIDER_TEST_VALUE"),
        Some(OsString::from("explicit-value")),
    );
    #[cfg(windows)]
    let args = vec![
        OsString::from("/C"),
        OsString::from(
            "if defined USER (echo %CODEAGENT_PROVIDER_TEST_VALUE%^|leaked) else (echo %CODEAGENT_PROVIDER_TEST_VALUE%^|scrubbed)",
        ),
    ];
    #[cfg(not(windows))]
    let args = vec![
        OsString::from("-c"),
        OsString::from(
            "if [ -n \"${USER+x}\" ]; then printf '%s|leaked' \"$CODEAGENT_PROVIDER_TEST_VALUE\"; else printf '%s|scrubbed' \"$CODEAGENT_PROVIDER_TEST_VALUE\"; fi",
        ),
    ];
    let mut request = spec(&fixture, args, CancellationToken::new());
    request.env = env;
    let outcome = executor.spawn(request).unwrap().wait().await.unwrap();
    assert_eq!(
        String::from_utf8_lossy(&outcome.stdout.bytes).trim(),
        "explicit-value|scrubbed"
    );
}

#[tokio::test]
async fn explicit_path_removal_prevents_ambient_executable_resolution() {
    let host = host_support::host(64);
    let fixture = fixture();
    let mut environment = SubprocessEnvironment::new();
    environment.insert(OsString::from("PATH"), None);
    let result = host
        .executor()
        .resolve_executable(&fixture.lookup, &environment)
        .await;
    assert!(matches!(
        result,
        Err(SubprocessError::ExecutableNotFound { .. })
    ));
}

#[tokio::test]
async fn merge_output_retains_both_streams_in_the_stdout_capture() {
    let host = host_support::host(64);
    let fixture = fixture();
    let executor = host.executor();
    #[cfg(windows)]
    let args = vec![
        OsString::from("/C"),
        OsString::from("<nul set /p =out & echo err 1>&2"),
    ];
    #[cfg(not(windows))]
    let args = vec![
        OsString::from("-c"),
        OsString::from("printf out; printf err >&2"),
    ];
    let mut request = spec(&fixture, args, CancellationToken::new());
    request.merge_output = true;
    let outcome = executor.spawn(request).unwrap().wait().await.unwrap();
    assert!(outcome.stdout.bytes.windows(3).any(|part| part == b"out"));
    assert!(outcome.stdout.bytes.windows(3).any(|part| part == b"err"));
    let out_position = outcome
        .stdout
        .bytes
        .windows(3)
        .position(|part| part == b"out")
        .expect("merged stdout fragment");
    let err_position = outcome
        .stdout
        .bytes
        .windows(3)
        .position(|part| part == b"err")
        .expect("merged stderr fragment");
    assert!(out_position < err_position);
    assert!(outcome.stderr.bytes.is_empty());
}

#[test]
fn invalid_paths_are_rejected_before_process_creation() {
    let host = host_support::host(64);
    let executor = host.executor();
    let environment = SubprocessEnvironment::new();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let error = runtime
        .block_on(executor.resolve_executable(OsStr::new("definitely-not-a-command"), &environment))
        .unwrap_err();
    assert!(matches!(error, SubprocessError::ExecutableNotFound { .. }));
}

#[test]
fn spawn_without_a_tokio_runtime_returns_before_creating_a_child() {
    let host = host_support::host(64);
    let directory = tempfile::tempdir().unwrap();
    let marker = directory.path().join("must-not-exist");
    let fixture = fixture();
    #[cfg(windows)]
    let args = vec![
        OsString::from("/C"),
        OsString::from("echo leaked > \"%CODEAGENT_MARKER%\""),
    ];
    #[cfg(not(windows))]
    let args = vec![
        OsString::from("-c"),
        OsString::from("printf leaked > \"$CODEAGENT_MARKER\""),
    ];
    let mut request = spec(&fixture, args, CancellationToken::new());
    request.env.insert(
        OsString::from("CODEAGENT_MARKER"),
        Some(marker.as_os_str().to_os_string()),
    );
    let error = match host.executor().spawn(request) {
        Ok(_) => panic!("spawn unexpectedly succeeded without a runtime"),
        Err(error) => error,
    };
    assert!(matches!(error, SubprocessError::Spawn { detail } if detail.contains("Tokio runtime")));
    assert!(
        !marker.exists(),
        "child was created before the runtime check"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn stdin_write_failures_are_returned_by_wait() {
    let host = host_support::host(64);
    let fixture = fixture();
    let mut request = spec(
        &fixture,
        vec![OsString::from("-c"), OsString::from("exec 0<&-; sleep 1")],
        CancellationToken::new(),
    );
    request.stdin = SubprocessStdin::Bytes(vec![b'x'; 4 * 1024 * 1024]);
    let result = tokio::time::timeout(
        Duration::from_secs(3),
        host.executor().spawn(request).unwrap().wait(),
    )
    .await
    .expect("closed stdin must not hang");
    assert!(matches!(result, Err(SubprocessError::Wait { detail }) if detail.contains("stdin")));
}

#[cfg(windows)]
#[tokio::test]
async fn stdin_write_failures_are_returned_by_wait() {
    let host = host_support::host(64);
    let fixture = fixture();
    let mut request = spec(
        &fixture,
        vec![
            OsString::from("/D"),
            OsString::from("/C"),
            OsString::from("exit 0"),
        ],
        CancellationToken::new(),
    );
    request.stdin = SubprocessStdin::Bytes(vec![b'x'; 16 * 1024 * 1024]);
    let result = tokio::time::timeout(
        Duration::from_secs(3),
        host.executor().spawn(request).unwrap().wait(),
    )
    .await
    .expect("closed stdin must not hang");
    assert!(matches!(result, Err(SubprocessError::Wait { detail }) if detail.contains("stdin")));
}

#[cfg(unix)]
#[tokio::test]
async fn terminate_kills_descendants_in_the_private_process_group() {
    let host = host_support::host(64);
    let directory = tempfile::tempdir().unwrap();
    let marker = directory.path().join("descendant-marker");
    let ready = directory.path().join("ready");
    let fixture = fixture();
    let mut request = spec(
        &fixture,
        vec![
            OsString::from("-c"),
            OsString::from(
                "(sleep 1; printf leaked > \"$CODEAGENT_MARKER\") & printf ready > \"$CODEAGENT_READY\"; wait",
            ),
        ],
        CancellationToken::new(),
    );
    request.env.insert(
        OsString::from("CODEAGENT_MARKER"),
        Some(marker.as_os_str().to_os_string()),
    );
    request.env.insert(
        OsString::from("CODEAGENT_READY"),
        Some(ready.as_os_str().to_os_string()),
    );
    let handle = host.executor().spawn(request).unwrap();
    wait_for_file(&ready).await;
    handle.terminate().await.unwrap();
    tokio::time::sleep(Duration::from_millis(1_200)).await;
    assert!(!marker.exists(), "descendant survived tree termination");
}

#[cfg(unix)]
#[test]
fn runtime_shutdown_kills_the_private_group_including_descendants() {
    let host = host_support::host(64);
    for merge_output in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let marker = directory.path().join("descendant-marker");
        let ready = directory.path().join("ready");
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let handle = runtime.block_on(async {
            let fixture = fixture();
            let mut request = spec(&fixture, vec!["-c".into(), "(sleep 1; printf leaked > \"$CODEAGENT_MARKER\") & printf ready > \"$CODEAGENT_READY\"; wait".into()], CancellationToken::new());
            request.merge_output = merge_output;
            request.env.insert("CODEAGENT_MARKER".into(), Some(marker.clone().into_os_string()));
            request.env.insert("CODEAGENT_READY".into(), Some(ready.clone().into_os_string()));
            let handle = host.executor().spawn(request).unwrap();
            wait_for_file(&ready).await;
            handle
        });
        // Keep the public handle alive: resource cleanup must follow the
        // supervisor's lifetime, independently of caller handle clones.
        drop(runtime);
        std::thread::sleep(Duration::from_millis(1200));
        assert!(
            !marker.exists(),
            "merge_output={merge_output}: descendant survived runtime shutdown"
        );
        drop(handle);
    }
}

#[cfg(windows)]
#[tokio::test]
async fn terminate_kills_descendants_with_taskkill_tree_semantics() {
    let host = host_support::host(64);
    let directory = tempfile::tempdir().unwrap();
    let marker = directory.path().join("descendant-marker");
    let ready = directory.path().join("ready");
    let child_script = directory.path().join("child.ps1");
    fs::write(
        &child_script,
        "Start-Sleep -Milliseconds 1200; [IO.File]::WriteAllText($env:CODEAGENT_MARKER, 'leaked')",
    )
    .unwrap();
    let powershell = PathBuf::from(std::env::var_os("SystemRoot").unwrap())
        .join("System32")
        .join("WindowsPowerShell")
        .join("v1.0")
        .join("powershell.exe");
    let fixture = fixture();
    let script = concat!(
        "$exe=Join-Path $env:SystemRoot 'System32\\WindowsPowerShell\\v1.0\\powershell.exe';",
        "$child=Start-Process -PassThru -WindowStyle Hidden $exe -ArgumentList '-NoProfile','-NonInteractive','-File',$env:CODEAGENT_CHILD_SCRIPT;",
        "[IO.File]::WriteAllText($env:CODEAGENT_READY,[string]$child.Id);",
        "Wait-Process -Id $child.Id"
    );
    let mut request = spec(
        &fixture,
        vec![
            OsString::from("-NoProfile"),
            OsString::from("-NonInteractive"),
            OsString::from("-Command"),
            OsString::from(script),
        ],
        CancellationToken::new(),
    );
    request.program = powershell;
    for (name, value) in [
        ("CODEAGENT_MARKER", marker.as_os_str()),
        ("CODEAGENT_READY", ready.as_os_str()),
        ("CODEAGENT_CHILD_SCRIPT", child_script.as_os_str()),
    ] {
        request
            .env
            .insert(OsString::from(name), Some(value.to_os_string()));
    }
    let handle = host.executor().spawn(request).unwrap();
    wait_for_file(&ready).await;
    handle.terminate().await.unwrap();
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    assert!(!marker.exists(), "descendant survived taskkill /T /F");
}

async fn wait_for_file(path: &std::path::Path) {
    tokio::time::timeout(Duration::from_secs(3), async {
        while !path.is_file() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("fixture did not become ready: {}", path.display()));
}

#[tokio::test]
async fn cancellation_reaches_descendants_after_the_root_exits() {
    let host = host_support::host(64);
    // Running the test executable as a fixture gives all three platforms the
    // same real parent/descendant topology, without shell job-control behavior.
    for mode in ["capture", "merged", "inherit"] {
        let directory = tempfile::tempdir().unwrap();
        let ready = directory.path().join("ready");
        let marker = directory.path().join("leaked");
        let fixture = fixture();
        let cancellation = CancellationToken::new();
        let mut request = spec(
            &fixture,
            vec![
                "--exact".into(),
                "orphan_parent_fixture".into(),
                "--nocapture".into(),
            ],
            cancellation.clone(),
        );
        request.program = std::env::current_exe().unwrap();
        request.env.insert(
            "CODEAGENT_ORPHAN_READY".into(),
            Some(ready.clone().into_os_string()),
        );
        request.env.insert(
            "CODEAGENT_ORPHAN_MARKER".into(),
            Some(marker.clone().into_os_string()),
        );
        if mode == "merged" {
            request.merge_output = true;
        }
        if mode == "inherit" {
            request.stdout = SubprocessOutputMode::Inherit;
            request.stderr = SubprocessOutputMode::Inherit;
        }
        let handle = host.executor().spawn(request).unwrap();
        wait_for_file(&ready).await;
        assert!(
            tokio::time::timeout(Duration::from_millis(100), handle.wait())
                .await
                .is_err(),
            "{mode}: wait finished while an owned descendant was alive"
        );
        if mode == "merged" {
            tokio::time::timeout(Duration::from_secs(2), handle.terminate())
                .await
                .expect("terminate must reach orphaned descendants")
                .unwrap();
        } else {
            cancellation.cancel();
        }
        let result = tokio::time::timeout(Duration::from_secs(2), handle.wait()).await;
        assert!(
            result.is_ok(),
            "{mode}: cancellation stopped when root exited"
        );
        result.unwrap().unwrap();
        #[cfg(windows)]
        {
            use windows_sys::Win32::{
                Foundation::CloseHandle,
                System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject},
            };
            let descendant: u32 = std::fs::read_to_string(&ready).unwrap().parse().unwrap();
            // SAFETY: observe only the descendant id written by this fixture.
            unsafe {
                let process = OpenProcess(PROCESS_SYNCHRONIZE, 0, descendant);
                if !process.is_null() {
                    let stopped = WaitForSingleObject(process, 0);
                    CloseHandle(process);
                    assert_eq!(
                        stopped, 0,
                        "{mode}: wait returned before descendant release"
                    );
                }
            }
        }
        // A completed wait must mean the owned process range has released its
        // resources, including descendants whose pipes are inherited.
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!marker.exists(), "{mode}: descendant survived cancellation");
    }
}

#[test]
fn orphan_parent_fixture() {
    process_range_fixture::orphan_parent_fixture();
}

#[cfg(windows)]
#[tokio::test]
async fn job_member_enumeration_drains_more_than_the_initial_pid_buffer() {
    let host = host_support::host(64);
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };
    const DESCENDANTS: usize = 24;
    let directory = tempfile::tempdir().unwrap();
    let ready = directory.path().join("members");
    let marker = directory.path().join("leaked");
    std::fs::create_dir(&ready).unwrap();
    let fixture = fixture();
    let mut request = spec(
        &fixture,
        vec![
            "--exact".into(),
            "orphan_parent_fixture".into(),
            "--nocapture".into(),
        ],
        CancellationToken::new(),
    );
    request.program = std::env::current_exe().unwrap();
    request.merge_output = true;
    request.env.insert(
        "CODEAGENT_ORPHAN_COUNT".into(),
        Some(DESCENDANTS.to_string().into()),
    );
    request.env.insert(
        "CODEAGENT_ORPHAN_READY".into(),
        Some(ready.clone().into_os_string()),
    );
    request.env.insert(
        "CODEAGENT_ORPHAN_MARKER".into(),
        Some(marker.clone().into_os_string()),
    );
    let handle = host.executor().spawn(request).unwrap();
    let mut descendants = Vec::new();
    for index in 0..DESCENDANTS {
        let identity = ready.join(index.to_string());
        wait_for_file(&identity).await;
        let pid = std::fs::read_to_string(identity).unwrap().parse().unwrap();
        // SAFETY: retain only descendants identified by this fixture, before
        // termination can recycle their numeric process IDs.
        let raw = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
        assert!(!raw.is_null());
        descendants.push(unsafe { OwnedHandle::from_raw_handle(raw) });
    }
    tokio::time::timeout(Duration::from_secs(5), handle.terminate())
        .await
        .expect("variable-size Job member query must not strand cleanup")
        .unwrap();
    for descendant in descendants {
        // SAFETY: these successful SYNCHRONIZE handles are still owned above.
        assert_eq!(
            unsafe { WaitForSingleObject(descendant.as_raw_handle(), 0) },
            0
        );
    }
    assert!(!marker.exists());
}

#[tokio::test]
async fn dropped_termination_receipt_still_releases_the_range_for_all_waiters() {
    let host = host_support::host(64);
    let directory = tempfile::tempdir().unwrap();
    let ready = directory.path().join("ready");
    let marker = directory.path().join("leaked");
    let fixture = fixture();
    let mut request = spec(
        &fixture,
        vec![
            "--exact".into(),
            "orphan_parent_fixture".into(),
            "--nocapture".into(),
        ],
        CancellationToken::new(),
    );
    request.program = std::env::current_exe().unwrap();
    request.merge_output = true;
    request.env.insert(
        "CODEAGENT_ORPHAN_READY".into(),
        Some(ready.clone().into_os_string()),
    );
    request.env.insert(
        "CODEAGENT_ORPHAN_MARKER".into(),
        Some(marker.clone().into_os_string()),
    );
    let handle = host.executor().spawn(request).unwrap();
    wait_for_file(&ready).await;
    #[cfg(windows)]
    let descendant = {
        use std::os::windows::io::{FromRawHandle, OwnedHandle};
        use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE};
        let pid = std::fs::read_to_string(&ready).unwrap().parse().unwrap();
        // SAFETY: retain the known fixture's identity before termination, and
        // transfer the successful handle to one OwnedHandle for cleanup.
        let raw = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
        assert!(!raw.is_null(), "descendant must still be alive");
        unsafe { OwnedHandle::from_raw_handle(raw) }
    };
    let mut termination = handle.terminate();
    std::future::poll_fn(|cx| {
        assert!(termination.as_mut().poll(cx).is_pending());
        std::task::Poll::Ready(())
    })
    .await;
    drop(termination);
    let mut waiters = tokio::task::JoinSet::new();
    for _ in 0..32 {
        let handle = handle.clone();
        waiters.spawn(async move { handle.wait().await });
    }
    let expected = tokio::time::timeout(Duration::from_secs(5), handle.wait())
        .await
        .expect("dropped terminate future must not cancel supervision")
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(result) = waiters.join_next().await {
            assert_eq!(result.unwrap().unwrap(), expected);
        }
    })
    .await
    .expect("every concurrent waiter must observe completion");
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        // SAFETY: the retained process handle is live and has SYNCHRONIZE access.
        assert_eq!(
            unsafe {
                windows_sys::Win32::System::Threading::WaitForSingleObject(
                    descendant.as_raw_handle(),
                    0,
                )
            },
            0,
            "completion must follow actual descendant exit"
        );
    }
    handle.terminate().await.unwrap();
    assert!(!marker.exists());
}

#[test]
fn orphan_descendant_fixture() {
    process_range_fixture::orphan_descendant_fixture();
}

#[cfg(windows)]
#[tokio::test]
async fn a_preheld_root_identity_survives_revoking_future_observation_rights() {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };
    let host = host_support::host(1);
    let directory = tempfile::tempdir().unwrap();
    let ready = directory.path().join("ready");
    let identity = directory.path().join("identity");
    let release = directory.path().join("release");
    let marker = directory.path().join("leaked");
    let fixture = fixture();
    let mut request = spec(
        &fixture,
        vec![
            "--exact".into(),
            "orphan_descendant_fixture".into(),
            "--nocapture".into(),
        ],
        CancellationToken::new(),
    );
    // Execute the revoking fixture as the root: its creation identity is held
    // by the provider before it can run. PID zero means no parent to await in
    // this Windows-only fixture; no PID-zero signal is ever sent.
    request.program = std::env::current_exe().unwrap();
    request
        .env
        .insert("CODEAGENT_ORPHAN_PARENT".into(), Some("0".into()));
    for (name, path) in [
        ("CODEAGENT_ORPHAN_READY", &ready),
        ("CODEAGENT_ORPHAN_MARKER", &marker),
        ("CODEAGENT_RESTRICTED_IDENTITY", &identity),
        ("CODEAGENT_RESTRICTED_RELEASE", &release),
    ] {
        request
            .env
            .insert(name.into(), Some(path.clone().into_os_string()));
    }
    let handle = host.executor().spawn(request).unwrap();
    wait_for_file(&identity).await;
    let pid = std::fs::read_to_string(&identity).unwrap().parse().unwrap();
    // SAFETY: retain this exact fixture identity before it revokes new opens.
    let raw = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
    assert!(!raw.is_null());
    let observer = unsafe { OwnedHandle::from_raw_handle(raw) };
    std::fs::write(&release, b"preheld identity").unwrap();
    wait_for_file(&ready).await;
    let denied = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
    assert!(denied.is_null());
    assert_eq!(std::io::Error::last_os_error().raw_os_error(), Some(5));
    tokio::time::timeout(Duration::from_secs(5), handle.terminate())
        .await
        .unwrap()
        .unwrap();
    // SAFETY: successful termination must mean this preheld identity signaled.
    assert_eq!(
        unsafe { WaitForSingleObject(observer.as_raw_handle(), 0) },
        0
    );
    assert_eq!(host.snapshot().occupied, 0);
    assert!(!marker.exists());
}

#[cfg(windows)]
#[tokio::test]
async fn a_process_restricted_at_creation_stays_owned_when_exit_cannot_be_confirmed() {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };
    let host = host_support::host(1);
    let directory = tempfile::tempdir().unwrap();
    let ready = directory.path().join("ready");
    let identity = directory.path().join("identity");
    let release = directory.path().join("release");
    let marker = directory.path().join("leaked");
    let fixture = fixture();
    let mut request = spec(
        &fixture,
        vec![
            "--exact".into(),
            "orphan_parent_fixture".into(),
            "--nocapture".into(),
        ],
        CancellationToken::new(),
    );
    request.program = std::env::current_exe().unwrap();
    for (name, path) in [
        ("CODEAGENT_ORPHAN_READY", &ready),
        ("CODEAGENT_ORPHAN_MARKER", &marker),
        ("CODEAGENT_RESTRICTED_IDENTITY", &identity),
        ("CODEAGENT_RESTRICTED_RELEASE", &release),
    ] {
        request
            .env
            .insert(name.into(), Some(path.clone().into_os_string()));
    }
    request
        .env
        .insert("CODEAGENT_RESTRICTED_AT_CREATION".into(), Some("1".into()));
    request.env.insert(
        "CODEAGENT_RESTRICTED_OBSERVER".into(),
        Some(std::process::id().to_string().into()),
    );
    let handle = host.executor().spawn(request).unwrap();
    wait_for_file(&identity).await;
    let (pid, descendant) = process_range_fixture::restricted_observer(&identity);
    // SAFETY: this is the native fixture whose creator supplied its identity.
    let denied = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
    assert!(denied.is_null());
    assert_eq!(std::io::Error::last_os_error().raw_os_error(), Some(5));
    std::fs::write(&release, b"observer owns exact identity").unwrap();
    wait_for_file(&ready).await;
    let result = tokio::time::timeout(Duration::from_secs(5), handle.terminate())
        .await
        .unwrap();
    assert!(
        matches!(result, Err(SubprocessError::Terminate { .. })),
        "{result:?}"
    );
    let retained = host.snapshot();
    assert_eq!(retained.occupied, 1);
    assert_eq!(
        retained.ranges[0].phase,
        codeagent_plugin_local_subprocess_executor::LocalSubprocessRangePhase::Unconfirmed
    );
    assert!(host.shutdown(Duration::from_millis(20)).await.is_err());
    assert_eq!(host.snapshot().occupied, 1);
    // SAFETY: the creation handle was copied into this observer; never use a
    // PID-derived handle after the child denied new process observations.
    assert_eq!(
        unsafe { WaitForSingleObject(descendant.as_raw_handle(), 5000) },
        0
    );
    assert!(!marker.exists());
}

#[cfg(windows)]
#[tokio::test]
async fn unconfirmed_termination_errors_are_idempotent_and_keep_the_range_owned() {
    let host = host_support::host(64);
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };
    for iteration in 0..16 {
        let directory = tempfile::tempdir().unwrap();
        let ready = directory.path().join("ready");
        let identity = directory.path().join("identity");
        let release = directory.path().join("release");
        let marker = directory.path().join("leaked");
        let fixture = fixture();
        let mut request = spec(
            &fixture,
            vec![
                "--exact".into(),
                "orphan_parent_fixture".into(),
                "--nocapture".into(),
            ],
            CancellationToken::new(),
        );
        request.program = std::env::current_exe().unwrap();
        request.stdout = SubprocessOutputMode::Inherit;
        request.stderr = SubprocessOutputMode::Inherit;
        for (name, path) in [
            ("CODEAGENT_ORPHAN_READY", &ready),
            ("CODEAGENT_ORPHAN_MARKER", &marker),
            ("CODEAGENT_RESTRICTED_IDENTITY", &identity),
            ("CODEAGENT_RESTRICTED_RELEASE", &release),
        ] {
            request
                .env
                .insert(name.into(), Some(path.clone().into_os_string()));
        }
        request
            .env
            .insert("CODEAGENT_RESTRICTED_AT_CREATION".into(), Some("1".into()));
        request.env.insert(
            "CODEAGENT_RESTRICTED_OBSERVER".into(),
            Some(std::process::id().to_string().into()),
        );
        let handle = host.executor().spawn(request).unwrap();
        wait_for_file(&identity).await;
        let (pid, descendant) = process_range_fixture::restricted_observer(&identity);
        // SAFETY: the creation-time DACL denies every new observer, including
        // the provider, while the duplicated creation HANDLE remains usable.
        let denied = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
        assert!(denied.is_null());
        assert_eq!(std::io::Error::last_os_error().raw_os_error(), Some(5));
        std::fs::write(&release, b"observer retained identity").unwrap();
        wait_for_file(&ready).await;
        let outcome = tokio::time::timeout(Duration::from_secs(5), handle.terminate())
            .await
            .expect("termination errors must complete without hanging");
        // SAFETY: the retained fixture process handle remains valid. Even on a
        // failed assertion below, wait for cleanup before deleting its directory.
        let eventual_exit = unsafe { WaitForSingleObject(descendant.as_raw_handle(), 5000) };
        assert!(
            matches!(outcome, Err(SubprocessError::Terminate { .. })),
            "fixture must exercise inaccessible creation identity: {outcome:?}"
        );
        assert_eq!(
            eventual_exit, 0,
            "fallback must kill the restricted descendant"
        );
        assert_eq!(
            handle.terminate().await,
            outcome,
            "termination error must be immutable"
        );
        let first_wait = handle.wait().await.unwrap_err();
        assert_eq!(handle.wait().await.unwrap_err(), first_wait);
        let retained = host.snapshot();
        assert_eq!(
            retained.occupied,
            iteration + 1,
            "Err is not a resource-release receipt"
        );
        assert!(retained.ranges.iter().all(|range| range.phase
            == codeagent_plugin_local_subprocess_executor::LocalSubprocessRangePhase::Unconfirmed));
        assert!(!marker.exists());
    }
}

#[cfg(windows)]
#[test]
fn runtime_shutdown_closes_the_job_after_the_root_has_exited() {
    let host = host_support::host(64);
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };
    let directory = tempfile::tempdir().unwrap();
    let ready = directory.path().join("ready");
    let marker = directory.path().join("leaked");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let descendant = runtime.block_on(async {
        let fixture = fixture();
        let mut request = spec(
            &fixture,
            vec![
                "--exact".into(),
                "orphan_parent_fixture".into(),
                "--nocapture".into(),
            ],
            CancellationToken::new(),
        );
        request.program = std::env::current_exe().unwrap();
        request.merge_output = true;
        request.env.insert(
            "CODEAGENT_ORPHAN_READY".into(),
            Some(ready.clone().into_os_string()),
        );
        request.env.insert(
            "CODEAGENT_ORPHAN_MARKER".into(),
            Some(marker.clone().into_os_string()),
        );
        let handle = host.executor().spawn(request).unwrap();
        wait_for_file(&ready).await;
        let pid = std::fs::read_to_string(&ready).unwrap().parse().unwrap();
        // SAFETY: observe only this fixture and retain its identity across the
        // runtime shutdown; OwnedHandle closes the acquired handle once.
        let raw = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
        assert!(!raw.is_null());
        let process = unsafe { OwnedHandle::from_raw_handle(raw) };
        assert_eq!(
            unsafe { WaitForSingleObject(process.as_raw_handle(), 0) },
            258
        );
        drop(handle);
        process
    });
    // Runtime shutdown aborts the supervisor without normal plugin retirement.
    // KILL_ON_JOB_CLOSE must still release the orphan and its merged pipe.
    runtime.shutdown_timeout(Duration::from_secs(2));
    assert_eq!(
        unsafe { WaitForSingleObject(descendant.as_raw_handle(), 2000) },
        0
    );
    assert!(!marker.exists());
}

#[tokio::test]
async fn merged_inherited_stderr_uses_the_stdout_destination() {
    let host = host_support::host(64);
    if std::env::var_os("CODEAGENT_MERGED_INHERIT_FIXTURE").is_some() {
        let fixture = fixture();
        #[cfg(windows)]
        let args = vec![
            "/D".into(),
            "/C".into(),
            "echo merged-stdout & echo merged-stderr 1>&2".into(),
        ];
        #[cfg(not(windows))]
        let args = vec![
            "-c".into(),
            "printf merged-stdout; printf merged-stderr >&2".into(),
        ];
        let mut request = spec(&fixture, args, CancellationToken::new());
        request.stdout = SubprocessOutputMode::Inherit;
        request.stderr = SubprocessOutputMode::Inherit;
        request.merge_output = true;
        host.executor()
            .spawn(request)
            .unwrap()
            .wait()
            .await
            .unwrap();
        return;
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "merged_inherited_stderr_uses_the_stdout_destination",
            "--nocapture",
        ])
        .env("CODEAGENT_MERGED_INHERIT_FIXTURE", "1")
        .output()
        .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("merged-stdout"), "{stdout}");
    assert!(stdout.contains("merged-stderr"), "{stdout}");
    assert!(!String::from_utf8_lossy(&output.stderr).contains("merged-stderr"));
}

#[tokio::test]
async fn file_output_streams_the_child_output_to_disk_without_a_parent_capture() {
    let host = host_support::host(64);
    let fixture = fixture();
    let dir = tempfile::tempdir().expect("output directory");
    let path = dir.path().join("stdout.log");
    #[cfg(windows)]
    let args = vec![OsString::from("/C"), OsString::from("echo file-output")];
    #[cfg(not(windows))]
    let args = vec![OsString::from("-c"), OsString::from("printf file-output")];
    let mut request = spec(&fixture, args, CancellationToken::new());
    request.stdout = SubprocessOutputMode::File { path: path.clone() };
    let outcome = host
        .executor()
        .spawn(request)
        .unwrap()
        .wait()
        .await
        .unwrap();
    assert_eq!(outcome.exit_code, Some(0));
    // The parent never reads these bytes: the stream stays empty in memory.
    assert!(outcome.stdout.bytes.is_empty());
    assert_eq!(outcome.stdout.total_bytes, 0);
    assert!(!outcome.stdout.truncated);
    let written = std::fs::read_to_string(&path).expect("output file");
    assert!(written.contains("file-output"), "{written:?}");
}

#[tokio::test]
async fn file_output_merges_stderr_into_the_same_file() {
    let host = host_support::host(64);
    let fixture = fixture();
    let dir = tempfile::tempdir().expect("output directory");
    let path = dir.path().join("merged.log");
    #[cfg(windows)]
    let args = vec![
        OsString::from("/C"),
        OsString::from("<nul set /p =file-out & echo file-err 1>&2"),
    ];
    #[cfg(not(windows))]
    let args = vec![
        OsString::from("-c"),
        OsString::from("printf file-out; printf file-err >&2"),
    ];
    let mut request = spec(&fixture, args, CancellationToken::new());
    request.stdout = SubprocessOutputMode::File { path: path.clone() };
    request.stderr = SubprocessOutputMode::File { path: path.clone() };
    request.merge_output = true;
    host.executor()
        .spawn(request)
        .unwrap()
        .wait()
        .await
        .unwrap();
    let written = std::fs::read_to_string(&path).expect("output file");
    assert!(written.contains("file-out"), "{written:?}");
    assert!(written.contains("file-err"), "{written:?}");
}

#[test]
fn file_output_rejects_stderr_without_a_merged_stdout_file() {
    let fixture = fixture();
    let dir = tempfile::tempdir().expect("output directory");
    let path = dir.path().join("stderr.log");
    let mut request = spec(&fixture, Vec::new(), CancellationToken::new());
    request.stderr = SubprocessOutputMode::File { path };
    let error = request
        .validate()
        .expect_err("stderr-only file output is invalid");
    assert!(
        matches!(error, SubprocessError::InvalidSpec { .. }),
        "{error}"
    );
}

#[test]
fn file_output_requires_an_absolute_path() {
    let fixture = fixture();
    let mut request = spec(&fixture, Vec::new(), CancellationToken::new());
    request.stdout = SubprocessOutputMode::File {
        path: PathBuf::from("relative.log"),
    };
    let error = request
        .validate()
        .expect_err("relative output paths are invalid");
    assert!(
        matches!(error, SubprocessError::InvalidSpec { .. }),
        "{error}"
    );
}
#[tokio::test]
async fn bounded_collectors_drain_large_binary_output_and_stdin() {
    let host = host_support::host(64);
    let fixture = fixture();
    let mut request = spec(
        &fixture,
        vec![
            "--exact".into(),
            "large_io_fixture".into(),
            "--nocapture".into(),
        ],
        CancellationToken::new(),
    );
    request.program = std::env::current_exe().unwrap();
    request
        .env
        .insert("CODEAGENT_LARGE_IO_FIXTURE".into(), Some("1".into()));
    request.stdin = SubprocessStdin::Bytes(vec![0xA5; 2 * 1024 * 1024]);
    request.stdout = SubprocessOutputMode::Capture { max_bytes: 4096 };
    request.stderr = SubprocessOutputMode::Capture { max_bytes: 2048 };
    let outcome = tokio::time::timeout(
        Duration::from_secs(5),
        host.executor().spawn(request).unwrap().wait(),
    )
    .await
    .expect("large I/O must drain")
    .unwrap();
    assert_eq!(outcome.exit_code, Some(0));
    assert_eq!(outcome.stdout.bytes, vec![0xA5; 4096]);
    assert!(outcome.stdout.total_bytes >= 2 * 1024 * 1024);
    assert!(outcome.stdout.truncated);
    assert_eq!(outcome.stderr.bytes, vec![0xFF; 2048]);
    assert_eq!(outcome.stderr.total_bytes, 1024 * 1024);
    assert!(outcome.stderr.truncated);
}

#[test]
fn large_io_fixture() {
    if std::env::var_os("CODEAGENT_LARGE_IO_FIXTURE").is_none() {
        return;
    }
    use std::io::{Read, Write};
    let mut bytes = Vec::new();
    std::io::stdin().read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes, vec![0xA5; 2 * 1024 * 1024]);
    std::io::stderr()
        .write_all(&vec![0xFF; 1024 * 1024])
        .unwrap();
    std::io::stdout().write_all(&bytes).unwrap();
    std::io::stdout().flush().unwrap();
    // Avoid the test harness appending text to this binary tail fixture.
    std::process::exit(0);
}

#[tokio::test]
async fn unlisted_ambient_secrets_are_scrubbed_in_a_separate_host_process() {
    let host = host_support::host(64);
    if std::env::var_os("CODEAGENT_ENV_SCRUB_HOST").is_some() {
        assert!(std::env::var_os("CODEAGENT_SECRET_FIXTURE").is_some());
        let fixture = fixture();
        #[cfg(windows)]
        let args = vec![
            "/D".into(),
            "/C".into(),
            "if defined CODEAGENT_SECRET_FIXTURE (echo leaked) else (echo scrubbed)".into(),
        ];
        #[cfg(not(windows))]
        let args = vec!["-c".into(), "if [ -n \"${CODEAGENT_SECRET_FIXTURE+x}\" ]; then printf leaked; else printf scrubbed; fi".into()];
        let outcome = host
            .executor()
            .spawn(spec(&fixture, args, CancellationToken::new()))
            .unwrap()
            .wait()
            .await
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&outcome.stdout.bytes).trim(),
            "scrubbed"
        );
        return;
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "unlisted_ambient_secrets_are_scrubbed_in_a_separate_host_process",
            "--nocapture",
        ])
        .env("CODEAGENT_ENV_SCRUB_HOST", "1")
        .env("CODEAGENT_SECRET_FIXTURE", "must-not-leak")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test]
async fn removing_path_never_searches_the_process_working_directory() {
    let host = host_support::host(64);
    const NAME: &str = "codeagent-path-removal-fixture.exe";
    if std::env::var_os("CODEAGENT_PATH_REMOVAL_HOST").is_some() {
        let mut environment = SubprocessEnvironment::new();
        environment.insert("PATH".into(), None);
        assert!(matches!(
            host.executor()
                .resolve_executable(OsStr::new(NAME), &environment)
                .await,
            Err(SubprocessError::ExecutableNotFound { .. })
        ));
        return;
    }
    let directory = tempfile::tempdir().unwrap();
    std::fs::copy(
        std::env::current_exe().unwrap(),
        directory.path().join(NAME),
    )
    .unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "removing_path_never_searches_the_process_working_directory",
            "--nocapture",
        ])
        .current_dir(directory.path())
        .env("CODEAGENT_PATH_REMOVAL_HOST", "1")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
