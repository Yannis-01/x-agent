use codeagent_plugin_local_subprocess_executor::{Factory, LocalSubprocessExecutorPlugin};
use cordis_plugin_sdk::{FiberState, PreparedPlugin, Runtime};
use core_contracts::CancellationToken;
use std::{ffi::OsString, io, path::PathBuf, time::Duration};
use subprocess_contracts::{
    StreamingProcessError, StreamingProcessLauncher, StreamingProcessSpec, SubprocessEnvironment,
    SubprocessError, SubprocessExecutor, SubprocessExecutorService, SubprocessOutputMode,
    SubprocessSpec, SubprocessStdin,
};

#[path = "support/host.rs"]
mod host_support;
#[path = "support/process_range_fixture.rs"]
mod process_range_fixture;

#[test]
fn orphan_parent_fixture() {
    process_range_fixture::orphan_parent_fixture();
}

#[test]
fn orphan_descendant_fixture() {
    process_range_fixture::orphan_descendant_fixture();
}

struct Foreign;

impl cordis_plugin_sdk::Plugin for Foreign {
    type Config = ();
    type Input = ();
    type PrepareError = std::convert::Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "tests.foreign"
    }
    fn prepare(&self, _: ()) -> Result<(), Self::PrepareError> {
        panic!("foreign component must not be prepared")
    }
    fn inject(&self, _: &()) -> cordis_plugin_sdk::InjectSpec {
        cordis_plugin_sdk::InjectSpec::none()
    }
    async fn apply(
        &self,
        _: cordis_plugin_sdk::PluginRunContext,
        _: &(),
    ) -> Result<(), Self::ApplyError> {
        panic!("foreign component must not be applied")
    }
}

#[tokio::test]
async fn factory_rejects_a_foreign_component_before_prepare() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let error = match Factory.activate(&runtime.context(), Foreign, ()).await {
        Ok(_) => panic!("foreign component must be rejected"),
        Err(error) => error,
    };
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
}

#[tokio::test]
async fn retired_services_reject_new_work_and_remount_does_not_revive_them() {
    let host = host_support::host(64);
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let activation = ctx
        .spawn(PreparedPlugin::prepare(LocalSubprocessExecutorPlugin, host.executor()).unwrap())
        .await
        .unwrap();
    assert_eq!(activation.state().state, FiberState::Active);
    // Retain a value snapshot to test the backend after Cordis withdrawal.
    let old = ctx
        .get::<SubprocessExecutorService>()
        .unwrap()
        .call(|service, _| service.clone())
        .unwrap();
    let program = fixture_program();
    assert!(
        old.resolve_executable(program.as_os_str(), &SubprocessEnvironment::new())
            .await
            .is_ok()
    );
    let running = old.spawn(long_running_spec()).unwrap();
    tokio::time::timeout(Duration::from_secs(3), activation.dispose())
        .await
        .expect("retirement must drain child processes")
        .unwrap();
    assert!(ctx.get::<SubprocessExecutorService>().is_err());
    tokio::time::timeout(Duration::from_millis(100), running.wait())
        .await
        .expect("retirement must finish admitted processes")
        .unwrap();
    assert!(matches!(
        old.spawn(long_running_spec()),
        Err(SubprocessError::Unavailable)
    ));
    assert!(matches!(
        old.resolve_executable(program.as_os_str(), &SubprocessEnvironment::new())
            .await,
        Err(SubprocessError::Unavailable)
    ));
    let streaming_spec = StreamingProcessSpec {
        program: fixture_program(),
        args: Vec::new(),
        cwd: std::env::current_dir().unwrap(),
        env: SubprocessEnvironment::new(),
    };
    assert!(matches!(
        old.start(streaming_spec).await,
        Err(StreamingProcessError::Unavailable)
    ));
    let replacement = ctx
        .spawn(PreparedPlugin::prepare(LocalSubprocessExecutorPlugin, host.executor()).unwrap())
        .await
        .unwrap();
    assert!(matches!(
        old.spawn(long_running_spec()),
        Err(SubprocessError::Unavailable)
    ));
    let current = ctx.get::<SubprocessExecutorService>().unwrap();
    let running = current
        .call(|current, _| current.spawn(long_running_spec()))
        .unwrap()
        .unwrap();
    replacement.dispose().await.unwrap();
    running.wait().await.unwrap();
}

fn fixture_program() -> PathBuf {
    #[cfg(windows)]
    {
        PathBuf::from(std::env::var_os("COMSPEC").unwrap())
    }
    #[cfg(not(windows))]
    {
        PathBuf::from("/bin/sh")
    }
}

fn long_running_spec() -> SubprocessSpec {
    #[cfg(windows)]
    let args = ["/D", "/C", "ping -n 6 127.0.0.1 >NUL"];
    #[cfg(not(windows))]
    let args = ["-c", "sleep 5", ""];
    SubprocessSpec {
        program: fixture_program(),
        args: args.into_iter().map(OsString::from).collect(),
        cwd: std::env::current_dir().unwrap(),
        env: SubprocessEnvironment::new(),
        stdin: SubprocessStdin::Ignore,
        stdout: SubprocessOutputMode::Capture { max_bytes: 1024 },
        stderr: SubprocessOutputMode::Capture { max_bytes: 1024 },
        merge_output: false,
        termination_grace: Duration::from_millis(100),
        cancellation: CancellationToken::new(),
        on_output: None,
    }
}

#[cfg(windows)]
#[tokio::test]
async fn failed_termination_cannot_be_forgotten_as_successful_plugin_drain() {
    let host = host_support::host(1);
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let activation = ctx
        .spawn(PreparedPlugin::prepare(LocalSubprocessExecutorPlugin, host.executor()).unwrap())
        .await
        .unwrap();
    let service = ctx
        .get::<SubprocessExecutorService>()
        .unwrap()
        .call(|service, _| service.clone())
        .unwrap();
    let directory = tempfile::tempdir().unwrap();
    let ready = directory.path().join("ready");
    let identity = directory.path().join("identity");
    let release = directory.path().join("release");
    let marker = directory.path().join("leaked");
    let mut request = long_running_spec();
    request.program = std::env::current_exe().unwrap();
    request.args = vec![
        "--exact".into(),
        "orphan_parent_fixture".into(),
        "--nocapture".into(),
    ];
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
    let handle = service.spawn(request).unwrap();
    wait_for_fixture_file(&identity).await;
    let (pid, descendant) = process_range_fixture::restricted_observer(&identity);
    // SAFETY: this native child has denied OpenProcess rights since creation;
    // only the creator's explicitly duplicated observer HANDLE has access.
    let denied = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
    assert!(denied.is_null());
    assert_eq!(std::io::Error::last_os_error().raw_os_error(), Some(5));
    std::fs::write(&release, b"observer retained identity").unwrap();
    wait_for_fixture_file(&ready).await;
    let operation = tokio::time::timeout(Duration::from_secs(5), handle.terminate())
        .await
        .expect("caller error must settle");
    assert!(
        matches!(operation, Err(SubprocessError::Terminate { .. })),
        "{operation:?}"
    );
    // A settled caller error must remain distinct from the Host resource receipt.
    tokio::task::yield_now().await;
    let report = tokio::time::timeout(Duration::from_secs(5), activation.dispose())
        .await
        .expect("retirement must report its cleanup failure")
        .unwrap();
    let retained = host.snapshot();
    assert_eq!(
        retained.occupied, 1,
        "unconfirmed range must retain its Host slot"
    );
    assert_eq!(
        retained.ranges[0].phase,
        codeagent_plugin_local_subprocess_executor::LocalSubprocessRangePhase::Unconfirmed
    );
    let replacement = ctx
        .spawn(PreparedPlugin::prepare(LocalSubprocessExecutorPlugin, host.executor()).unwrap())
        .await
        .unwrap();
    let remounted = ctx.get::<SubprocessExecutorService>().unwrap();
    let bypass = directory.path().join("capacity-bypass");
    let mut bypass_request = long_running_spec();
    #[cfg(windows)]
    {
        bypass_request.args = vec![
            "/D".into(),
            "/C".into(),
            "echo bypass > \"%CODEAGENT_REMOUNT_MARKER%\"".into(),
        ];
    }
    bypass_request.env.insert(
        "CODEAGENT_REMOUNT_MARKER".into(),
        Some(bypass.clone().into_os_string()),
    );
    assert!(
        matches!(
            service.spawn(bypass_request.clone()),
            Err(SubprocessError::Unavailable)
        ),
        "old generation must stay closed"
    );
    assert!(
        matches!(
            remounted
                .call(|remounted, _| remounted.spawn(bypass_request))
                .unwrap(),
            Err(SubprocessError::Unavailable)
        ),
        "same Host remount must not reset capacity"
    );
    assert!(!bypass.exists());
    replacement.dispose().await.unwrap();
    let shutdown = tokio::time::timeout(
        Duration::from_secs(1),
        host.shutdown(Duration::from_millis(20)),
    )
    .await
    .expect("Host shutdown must return a finite failure");
    assert!(matches!(
        shutdown,
        Err(codeagent_plugin_local_subprocess_executor::LocalSubprocessShutdownError::Failed(_))
    ));
    assert_eq!(host.snapshot().occupied, 1);
    // SAFETY: preserve this identity until its actual exit even if the report
    // assertion fails, so fixture cleanup never races a live descendant.
    let at_report = unsafe { WaitForSingleObject(descendant.as_raw_handle(), 0) };
    let eventual = unsafe { WaitForSingleObject(descendant.as_raw_handle(), 5000) };
    assert_eq!(eventual, 0);
    assert!(!marker.exists());
    assert!(
        !report.cleanup_failures.is_empty(),
        "unconfirmed process cleanup was forgotten; DisposeReport={report:?}; descendant_at_report={at_report}"
    );
}

#[cfg(windows)]
async fn wait_for_fixture_file(path: &std::path::Path) {
    tokio::time::timeout(Duration::from_secs(3), async {
        while !path.is_file() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("fixture did not become ready: {}", path.display()));
}
