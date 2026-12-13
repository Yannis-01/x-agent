use super::*;
use std::{
    path::PathBuf,
    sync::{
        Condvar,
        atomic::{AtomicBool, AtomicU32},
    },
};
use subprocess_contracts::{
    SubprocessEnvironment, SubprocessExecutor, SubprocessOutputMode, SubprocessSpec,
    SubprocessStdin,
};

pub(crate) struct ExternalWriter {
    writer: Mutex<Option<std::fs::File>>,
    reader: Mutex<Option<std::sync::Weak<super::super::pipe::Reader>>>,
}
impl ExternalWriter {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            writer: Mutex::new(None),
            reader: Mutex::new(None),
        })
    }
    pub(crate) fn attach(&self, reader: &Arc<super::super::pipe::Reader>, writer: &std::fs::File) {
        *self.writer.lock().unwrap() = Some(writer.try_clone().unwrap());
        *self.reader.lock().unwrap() = Some(Arc::downgrade(reader));
    }
    fn reader(&self) -> Arc<super::super::pipe::Reader> {
        self.reader
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .upgrade()
            .unwrap()
    }
}

pub(crate) struct ReleaseBarrier {
    pub(crate) cleanup_error: Option<&'static str>,
    entered: AtomicBool,
    released: AtomicBool,
    changed: Notify,
}
impl ReleaseBarrier {
    fn new(error: Option<&'static str>) -> Arc<Self> {
        Arc::new(Self {
            cleanup_error: error,
            entered: AtomicBool::new(false),
            released: AtomicBool::new(false),
            changed: Notify::new(),
        })
    }
    pub(crate) async fn wait_release(&self) {
        self.entered.store(true, Ordering::Release);
        self.changed.notify_waiters();
        loop {
            let notified = self.changed.notified();
            if self.released.load(Ordering::Acquire) {
                return;
            }
            notified.await;
        }
    }
    async fn entered(&self) {
        loop {
            let notified = self.changed.notified();
            if self.entered.load(Ordering::Acquire) {
                return;
            }
            notified.await;
        }
    }
    fn release(&self) {
        self.released.store(true, Ordering::Release);
        self.changed.notify_waiters();
    }
}
pub(crate) struct CreationBarrier {
    entered: AtomicBool,
    native_pid: AtomicU32,
    released: Mutex<bool>,
    wake: Condvar,
    changed: Notify,
}
impl CreationBarrier {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            entered: AtomicBool::new(false),
            native_pid: AtomicU32::new(0),
            released: Mutex::new(false),
            wake: Condvar::new(),
            changed: Notify::new(),
        })
    }
    pub(crate) fn enter_and_wait(&self) {
        self.entered.store(true, Ordering::Release);
        self.changed.notify_waiters();
        let mut released = self.released.lock().unwrap();
        while !*released {
            released = self.wake.wait(released).unwrap();
        }
    }
    pub(crate) fn native_created(&self, pid: u32) {
        self.native_pid.store(pid, Ordering::Release);
    }
    async fn entered(&self) {
        loop {
            let notified = self.changed.notified();
            if self.entered.load(Ordering::Acquire) {
                return;
            }
            notified.await;
        }
    }
    fn release(&self) {
        *self.released.lock().unwrap() = true;
        self.wake.notify_all();
    }
}
struct OpenCreationOnDrop(Arc<CreationBarrier>);
impl Drop for OpenCreationOnDrop {
    fn drop(&mut self) {
        self.0.release();
    }
}

pub(crate) struct IoDropBarrier {
    dropping: Arc<CreationBarrier>,
    joined: AtomicBool,
    join_changed: Notify,
}
impl IoDropBarrier {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            dropping: CreationBarrier::new(),
            joined: AtomicBool::new(false),
            join_changed: Notify::new(),
        })
    }
    pub(crate) fn join_started(&self) {
        self.joined.store(true, Ordering::Release);
        self.join_changed.notify_waiters();
    }
    async fn joined(&self) {
        loop {
            let changed = self.join_changed.notified();
            if self.joined.load(Ordering::Acquire) {
                return;
            }
            changed.await;
        }
    }
}
pub(crate) struct IoDropGuard(pub(crate) Arc<IoDropBarrier>);
impl Drop for IoDropGuard {
    fn drop(&mut self) {
        self.0.dropping.enter_and_wait();
    }
}

fn host() -> LocalSubprocessHost {
    codeagent_environment_host::ensure_test_host();
    LocalSubprocessHost::new(LocalSubprocessHostConfig {
        capacity: NonZeroUsize::new(1).unwrap(),
        retirement_observation_timeout: Duration::from_millis(20),
        post_kill_confirmation_timeout: Duration::from_millis(100),
    })
    .unwrap()
}
fn finished_spec() -> SubprocessSpec {
    #[cfg(windows)]
    let (program, args) = (
        PathBuf::from(std::env::var_os("COMSPEC").unwrap()),
        vec!["/D".into(), "/C".into(), "exit 0".into()],
    );
    #[cfg(unix)]
    let (program, args) = (PathBuf::from("/bin/sh"), vec!["-c".into(), "exit 0".into()]);
    SubprocessSpec {
        program,
        args,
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

#[tokio::test]
async fn error_settlement_cannot_return_a_slot_or_finish_retirement_before_resource_proof() {
    let host = host();
    let view = host.executor();
    let scope = ScopeGate::new();
    let barrier = ReleaseBarrier::new(Some("controlled cleanup failure"));
    *host.inner.next_release_barrier.lock().unwrap() = Some(barrier.clone());
    let handle = view
        .spawn_scoped(finished_spec(), Some(scope.clone()))
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), barrier.entered())
        .await
        .unwrap();
    let error = handle.wait().await.unwrap_err();
    assert_eq!(host.snapshot().occupied, 1);
    assert_eq!(scope.ids.lock().unwrap().len(), 1);
    assert!(view.retire_scope(&scope).await.is_err());
    assert!(host.shutdown(Duration::from_millis(20)).await.is_err());
    assert_eq!(host.snapshot().occupied, 1);
    assert_eq!(scope.ids.lock().unwrap().len(), 1);
    barrier.release();
    let failure = host.shutdown(Duration::from_secs(1)).await.unwrap_err();
    match failure {
        LocalSubprocessShutdownError::Failed(report) => {
            assert!(report.all_released);
            assert_eq!(report.snapshot.occupied, 0);
            assert_eq!(report.snapshot.cleanup_failure_count, 1);
        }
        other => panic!("{other:?}"),
    }
    assert!(scope.ids.lock().unwrap().is_empty());
    assert_eq!(handle.wait().await.unwrap_err(), error);
    assert!(
        view.retire_scope(&scope).await.is_err(),
        "released cleanup error must remain reported"
    );
}

#[tokio::test]
async fn released_stdin_error_keeps_the_operation_error_but_returns_the_scope_slot() {
    let host = host();
    let view = host.executor();
    let scope = ScopeGate::new();
    let barrier = ReleaseBarrier::new(None);
    *host.inner.next_release_barrier.lock().unwrap() = Some(barrier.clone());
    let mut spec = finished_spec();
    spec.stdin = SubprocessStdin::Bytes(vec![b'x'; 16 * 1024 * 1024]);
    let handle = view.spawn_scoped(spec, Some(scope.clone())).unwrap();
    tokio::time::timeout(Duration::from_secs(2), barrier.entered())
        .await
        .unwrap();
    let error = handle.wait().await.unwrap_err();
    assert_eq!(host.snapshot().occupied, 1);
    assert!(
        view.retire_scope(&scope).await.is_err(),
        "an error result is not yet a release receipt"
    );
    barrier.release();
    let started = std::time::Instant::now();
    while host.snapshot().occupied != 0 {
        assert!(started.elapsed() < Duration::from_secs(1));
        tokio::task::yield_now().await;
    }
    assert_eq!(handle.wait().await.unwrap_err(), error);
    assert_eq!(host.snapshot().cleanup_failure_count, 0);
    assert!(scope.ids.lock().unwrap().is_empty());
    assert!(view.retire_scope(&scope).await.is_ok());
    view.spawn(finished_spec()).unwrap().wait().await.unwrap();
}

#[tokio::test]
async fn owner_drop_does_not_wait_for_a_reserved_os_creation_call() {
    let host = host();
    let view = host.executor();
    let observer = host.observer();
    let barrier = CreationBarrier::new();
    *host.inner.next_creation_barrier.lock().unwrap() = Some(barrier.clone());
    let _open = OpenCreationOnDrop(barrier.clone());
    let runtime = tokio::runtime::Handle::current();
    let thread = std::thread::spawn(move || {
        let _entered = runtime.enter();
        view.spawn(finished_spec())
    });
    tokio::time::timeout(Duration::from_secs(1), barrier.entered())
        .await
        .unwrap();
    assert_eq!(
        host.snapshot().ranges[0].phase,
        LocalSubprocessRangePhase::Reserved
    );
    let start = std::time::Instant::now();
    drop(host);
    assert!(start.elapsed() < Duration::from_millis(200));
    barrier.release();
    assert!(matches!(
        thread.join().unwrap(),
        Err(SubprocessError::Unavailable)
    ));
    assert_eq!(
        observer.snapshot().phase,
        LocalSubprocessHostPhase::OwnerDropped
    );
}

#[tokio::test]
async fn late_native_registration_forces_the_range_and_closes_io_without_driving_the_runtime() {
    let host = host();
    let observer = host.observer();
    let view = host.executor();
    let barrier = CreationBarrier::new();
    let external = ExternalWriter::new();
    *host.inner.next_registration_barrier.lock().unwrap() = Some(barrier.clone());
    *host.inner.next_external_writer.lock().unwrap() = Some(external.clone());
    let _open = OpenCreationOnDrop(barrier.clone());
    let runtime = tokio::runtime::Handle::current();
    let thread = std::thread::spawn(move || {
        let _entered = runtime.enter();
        let mut spec = finished_spec();
        #[cfg(windows)]
        {
            spec.args = vec!["/D".into(), "/C".into(), "ping -n 8 127.0.0.1 >NUL".into()];
        }
        #[cfg(unix)]
        {
            spec.args = vec!["-c".into(), "sleep 8".into()];
        }
        spec.merge_output = true;
        view.spawn(spec)
    });
    tokio::time::timeout(Duration::from_secs(1), barrier.entered())
        .await
        .unwrap();
    let pid = barrier.native_pid.load(Ordering::Acquire);
    assert_ne!(pid, 0, "the fixture must stop after OS creation");
    #[cfg(windows)]
    let process = {
        use std::os::windows::io::FromRawHandle;
        // SAFETY: observe only the native root created by this controlled call.
        let raw = unsafe {
            windows_sys::Win32::System::Threading::OpenProcess(
                windows_sys::Win32::System::Threading::PROCESS_SYNCHRONIZE,
                0,
                pid,
            )
        };
        assert!(!raw.is_null());
        unsafe { std::os::windows::io::OwnedHandle::from_raw_handle(raw) }
    };
    drop(host);
    barrier.release();
    // Deliberately perform no await before these assertions: a current-thread
    // runtime cannot poll the newly registered IO tasks or aborted supervisor.
    let handle = thread.join().unwrap().unwrap();
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        // SAFETY: retained identity from the exact fixture root above.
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
    use std::io::Write;
    assert!(
        external
            .writer
            .lock()
            .unwrap()
            .as_mut()
            .unwrap()
            .write_all(b"closed")
            .is_err()
    );
    assert_eq!(
        observer.snapshot().phase,
        LocalSubprocessHostPhase::OwnerDropped
    );
    assert_eq!(
        observer.snapshot().ranges[0].phase,
        LocalSubprocessRangePhase::Unconfirmed
    );
    assert!(
        tokio::time::timeout(Duration::from_secs(1), handle.wait())
            .await
            .unwrap()
            .is_err()
    );
}

#[tokio::test]
async fn shutdown_accounts_for_reserved_creation_without_starting_a_child_after_closure() {
    let host = host();
    let view = host.executor();
    let barrier = CreationBarrier::new();
    *host.inner.next_creation_barrier.lock().unwrap() = Some(barrier.clone());
    let _open = OpenCreationOnDrop(barrier.clone());
    let runtime = tokio::runtime::Handle::current();
    let thread = std::thread::spawn(move || {
        let _entered = runtime.enter();
        view.spawn(finished_spec())
    });
    tokio::time::timeout(Duration::from_secs(1), barrier.entered())
        .await
        .unwrap();
    assert!(host.shutdown(Duration::from_millis(10)).await.is_err());
    assert_eq!(host.snapshot().occupied, 1);
    barrier.release();
    assert!(matches!(
        thread.join().unwrap(),
        Err(SubprocessError::Cancelled)
    ));
    assert!(
        host.shutdown(Duration::from_millis(10))
            .await
            .unwrap()
            .all_released
    );
}

#[tokio::test]
async fn repeated_no_process_created_proofs_clear_scope_ids_instead_of_accumulating_history() {
    let host = host();
    let scope = ScopeGate::new();
    let view = host.executor();
    let directory = tempfile::tempdir().unwrap();
    for _ in 0..128 {
        let mut spec = finished_spec();
        spec.program = directory.path().join("missing");
        assert!(matches!(
            view.spawn_scoped(spec, Some(scope.clone())),
            Err(SubprocessError::ExecutableNotFound { .. })
        ));
        assert!(scope.ids.lock().unwrap().is_empty());
        assert_eq!(host.snapshot().occupied, 0);
    }
    assert_eq!(host.snapshot().released_total, 128);
}

#[tokio::test]
async fn owner_drop_never_waits_for_the_resource_mutex_held_by_a_live_supervisor() {
    let host = host();
    let observer = host.observer();
    let barrier = ReleaseBarrier::new(None);
    *host.inner.next_release_barrier.lock().unwrap() = Some(barrier.clone());
    let handle = host.executor().spawn(finished_spec()).unwrap();
    tokio::time::timeout(Duration::from_secs(2), barrier.entered())
        .await
        .unwrap();
    let start = std::time::Instant::now();
    drop(host);
    assert!(start.elapsed() < Duration::from_millis(200));
    assert!(
        tokio::time::timeout(Duration::from_secs(1), handle.wait())
            .await
            .unwrap()
            .is_err()
    );
    assert_eq!(
        observer.snapshot().phase,
        LocalSubprocessHostPhase::OwnerDropped
    );
    assert_eq!(observer.snapshot().occupied, 1);
    assert_eq!(
        observer.snapshot().ranges[0].phase,
        LocalSubprocessRangePhase::Unconfirmed
    );
}

#[tokio::test]
async fn owner_drop_closes_a_pending_merged_pump_even_when_an_external_writer_keeps_eof_open() {
    let host = host();
    let external = ExternalWriter::new();
    *host.inner.next_external_writer.lock().unwrap() = Some(external.clone());
    let mut spec = finished_spec();
    spec.merge_output = true;
    let handle = host.executor().spawn(spec).unwrap();
    let reader = external.reader();
    assert!(
        tokio::time::timeout(Duration::from_millis(30), handle.wait())
            .await
            .is_err()
    );
    let start = std::time::Instant::now();
    drop(host);
    assert!(start.elapsed() < Duration::from_millis(200));
    assert!(
        tokio::time::timeout(Duration::from_secs(1), handle.wait())
            .await
            .unwrap()
            .is_err()
    );
    let mut byte = [0];
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            if reader.read(&mut byte).await.is_err() {
                break;
            }
        }
    })
    .await
    .expect("Host Drop must actually close the pending reader despite the retained writer");
    use std::io::Write;
    assert!(
        external
            .writer
            .lock()
            .unwrap()
            .as_mut()
            .unwrap()
            .write_all(b"closed")
            .is_err()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn aborted_supervisor_retains_the_slot_until_the_taken_io_task_actually_finishes_dropping() {
    let host = host();
    let scope = ScopeGate::new();
    let external = ExternalWriter::new();
    let barrier = IoDropBarrier::new();
    let _open_on_panic = OpenCreationOnDrop(barrier.dropping.clone());
    *host.inner.next_external_writer.lock().unwrap() = Some(external.clone());
    *host.inner.next_io_drop_barrier.lock().unwrap() = Some(barrier.clone());
    let mut spec = finished_spec();
    spec.merge_output = true;
    let view = host.executor();
    let handle = view.spawn_scoped(spec, Some(scope.clone())).unwrap();
    let (state, supervisor) = {
        let gate = host.inner.gate.lock().unwrap();
        let record = gate.entries.values().next().unwrap();
        (
            record.state.clone(),
            record.worker.as_ref().unwrap().abort_handle(),
        )
    };
    tokio::time::timeout(Duration::from_secs(2), barrier.joined())
        .await
        .unwrap();
    supervisor.abort();
    tokio::time::timeout(Duration::from_secs(2), barrier.dropping.entered())
        .await
        .unwrap();
    let error = tokio::time::timeout(Duration::from_secs(1), handle.wait())
        .await
        .unwrap()
        .unwrap_err();
    let owner = state.resources.lock().unwrap().as_ref().unwrap().clone();
    {
        let held = owner
            .try_lock()
            .expect("aborted supervisor releases its resource mutex");
        let resources = held.as_ref().unwrap();
        assert!(
            resources.stdout_task.is_none(),
            "the collector took the JoinHandle before cancellation"
        );
        assert_eq!(resources.io_receipts.len(), 1);
        assert!(
            !resources.io_receipts[0].is_finished(),
            "abort cannot finish while the actual future's destructor is blocked"
        );
    }
    // Actual endpoint closure and task completion are separate receipts. The
    // native pipe must already be closed while the IO task is still dropping.
    use std::io::Write;
    assert!(
        external
            .writer
            .lock()
            .unwrap()
            .as_mut()
            .unwrap()
            .write_all(b"closed")
            .is_err()
    );
    assert!(host.shutdown(Duration::from_millis(20)).await.is_err());
    assert!(view.retire_scope(&scope).await.is_err());
    assert_eq!(host.snapshot().occupied, 1);
    assert_eq!(scope.ids.lock().unwrap().len(), 1);
    barrier.dropping.release();
    let report = host.shutdown(Duration::from_secs(1)).await.unwrap_err();
    match report {
        LocalSubprocessShutdownError::Failed(report) => {
            assert!(report.all_released, "{report:?}");
            assert_eq!(report.snapshot.occupied, 0);
            assert_eq!(report.snapshot.cleanup_failure_count, 1);
        }
        other => panic!("{other:?}"),
    }
    assert!(scope.ids.lock().unwrap().is_empty());
    assert_eq!(handle.wait().await.unwrap_err(), error);
}

#[test]
fn runtime_shutdown_closes_a_pending_merged_pump_without_a_blocking_worker() {
    let host = host();
    let external = ExternalWriter::new();
    *host.inner.next_external_writer.lock().unwrap() = Some(external.clone());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let handle = runtime.block_on(async {
        let mut spec = finished_spec();
        spec.merge_output = true;
        let handle = host.executor().spawn(spec).unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(30), handle.wait())
                .await
                .is_err()
        );
        handle
    });
    let reader = external.reader();
    let start = std::time::Instant::now();
    drop(runtime);
    assert!(start.elapsed() < Duration::from_millis(200));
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
        let mut byte = [0];
        assert!(
            tokio::time::timeout(Duration::from_secs(1), reader.read(&mut byte))
                .await
                .unwrap()
                .is_err()
        );
    });
    use std::io::Write;
    assert!(
        external
            .writer
            .lock()
            .unwrap()
            .as_mut()
            .unwrap()
            .write_all(b"closed")
            .is_err()
    );
}

#[cfg(windows)]
#[test]
fn stalled_helper_fixture() {
    if std::env::var_os("CODEAGENT_STALLED_HELPER_FIXTURE").is_some() {
        std::thread::sleep(Duration::from_secs(30));
    }
}

#[cfg(windows)]
#[tokio::test]
async fn a_stalled_termination_helper_is_bounded_and_its_actual_owner_is_retained_for_confirmation()
{
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };
    let host = host();
    let mut spec = finished_spec();
    spec.program = std::env::current_exe().unwrap();
    spec.args = vec![
        "--exact".into(),
        "executor::host::tests::stalled_helper_fixture".into(),
        "--nocapture".into(),
    ];
    spec.env
        .insert("CODEAGENT_STALLED_HELPER_FIXTURE".into(), Some("1".into()));
    spec.termination_grace = Duration::from_millis(200);
    let handle = host.executor().spawn(spec).unwrap();
    let state = host
        .inner
        .gate
        .lock()
        .unwrap()
        .entries
        .values()
        .next()
        .unwrap()
        .state
        .clone();
    let tree = state.control.lock().unwrap().as_ref().unwrap().clone();
    tree.taskkill_stall.store(true, Ordering::Release);
    let observe = |pid| {
        // SAFETY: each PID comes from the retained private range/helper owner,
        // whose creation HANDLE keeps its native object identity alive.
        let raw = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
        assert!(!raw.is_null());
        unsafe { std::os::windows::io::OwnedHandle::from_raw_handle(raw) }
    };
    let root = observe(tree.root_pid());
    let waiter = handle.clone();
    let started = std::time::Instant::now();
    let termination = tokio::spawn(async move { waiter.terminate().await });
    let helper = tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            if let Some(pid) = tree.helper_pids().first() {
                break observe(*pid);
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let result = tokio::time::timeout(Duration::from_secs(2), termination)
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(result, Err(SubprocessError::Terminate { .. })),
        "{result:?}"
    );
    assert!(started.elapsed() < Duration::from_secs(2));
    // SAFETY: both pre-held observer identities are retained throughout.
    assert_eq!(unsafe { WaitForSingleObject(root.as_raw_handle(), 0) }, 0);
    assert_eq!(unsafe { WaitForSingleObject(helper.as_raw_handle(), 0) }, 0);
    let report = host.shutdown(Duration::from_secs(1)).await.unwrap_err();
    match report {
        LocalSubprocessShutdownError::Failed(report) => {
            assert!(report.all_released, "{report:?}");
            assert_eq!(report.snapshot.occupied, 0);
            assert_eq!(report.snapshot.cleanup_failure_count, 1);
        }
        other => panic!("{other:?}"),
    }
    assert!(
        handle.wait().await.is_err(),
        "cleanup confirmation must preserve the operation error"
    );
}
