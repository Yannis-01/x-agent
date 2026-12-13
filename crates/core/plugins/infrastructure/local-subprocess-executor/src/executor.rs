//! Production local implementation of the provider-neutral subprocess port.
//!
//! One supervisor owns each child, its bounded output collectors, stdin
//! writer, cancellation, and process-tree termination. Handles only signal or
//! observe that supervisor, so repeated and concurrent wait/terminate calls
//! share one immutable result.

use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    fs, io,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use subprocess_contracts::{
    CapturedStream, SubprocessEnvironment, SubprocessError, SubprocessExecutor, SubprocessFuture,
    SubprocessHandle, SubprocessOutcome, SubprocessOutputMode, SubprocessSpec, SubprocessStdin,
};
use tokio::{
    process::{Child, Command},
    sync::Notify,
    task::JoinHandle,
};

mod host;
mod pipe;
use crate::plugin::ScopeGate;
pub use host::{
    LocalSubprocessHost, LocalSubprocessHostConfig, LocalSubprocessHostObserver,
    LocalSubprocessHostPhase, LocalSubprocessHostSnapshot, LocalSubprocessRangePhase,
    LocalSubprocessRangeSnapshot, LocalSubprocessShutdownError, LocalSubprocessShutdownReport,
};
mod process_tree;
use process_tree::ProcessTree;

/// Ambient variables needed for ordinary local executable lookup and startup.
/// All other ambient state (including credentials) is scrubbed before spawn.
const AMBIENT_ENV_ALLOWLIST: &[&str] = &[
    "PATH",
    "PATHEXT",
    "SystemRoot",
    "SYSTEMROOT",
    "TEMP",
    "TMP",
    "HOME",
    "USERPROFILE",
];

#[cfg(windows)]
const WINDOWS_ENV_ALLOWLIST: &[&str] = &[
    "windir",
    "WINDIR",
    "SystemDrive",
    "ComSpec",
    "HOMEDRIVE",
    "HOMEPATH",
    "LOCALAPPDATA",
    "APPDATA",
    "ProgramData",
    "ProgramFiles",
    "ProgramFiles(x86)",
    "CommonProgramFiles",
    "CommonProgramFiles(x86)",
    "CommonProgramW6432",
    "ProgramW6432",
    "PROCESSOR_ARCHITECTURE",
    "NUMBER_OF_PROCESSORS",
    "OS",
    "USERNAME",
    "USERDOMAIN",
    "COMPUTERNAME",
    "PUBLIC",
    "ALLUSERSPROFILE",
];

/// Executes local programs with a scrubbed startup environment and bounded tails.
///
/// Explicit environment entries override the startup allowlist; removals do not
/// fall back to ambient executable lookup. Relative PATH entries are ignored
/// because executable resolution has no caller working directory.
///
/// The explicit Host owns each private Unix process group or Windows Job Object. Wait
/// completes after the root, descendants and their I/O finish, and cancellation
/// remains effective after root exit. The Cordis plugin additionally closes
/// admission and terminates admitted ranges when its generation retires.
#[derive(Clone)]
pub struct LocalSubprocessExecutor {
    host: Weak<host::HostInner>,
}

impl LocalSubprocessExecutor {
    fn ambient_environment() -> SubprocessEnvironment {
        let mut result = BTreeMap::new();
        let keys = AMBIENT_ENV_ALLOWLIST.iter().copied();
        #[cfg(windows)]
        let keys = keys.chain(WINDOWS_ENV_ALLOWLIST.iter().copied());
        for key in keys {
            if let Some(value) = crate::env_access::ENVIRONMENT.var_os(key) {
                remove_environment_key(&mut result, OsStr::new(key));
                result.insert(OsString::from(key), Some(value));
            }
        }
        result
    }

    fn effective_environment(overrides: &SubprocessEnvironment) -> SubprocessEnvironment {
        let mut result = Self::ambient_environment();
        for (key, value) in overrides {
            // Windows names are case-insensitive. Removing an equivalent key
            // first also prevents duplicate PATH spellings from being passed
            // to CreateProcess.
            remove_environment_key(&mut result, key);
            if let Some(value) = value {
                result.insert(key.clone(), Some(value.clone()));
            }
        }
        result
    }

    fn environment_value(environment: &SubprocessEnvironment, name: &str) -> Option<OsString> {
        environment.iter().find_map(|(key, value)| {
            let matches = if cfg!(windows) {
                key.to_string_lossy().eq_ignore_ascii_case(name)
            } else {
                key == name
            };
            matches.then(|| value.clone()).flatten()
        })
    }

    fn path_candidates(command: &OsStr, environment: &SubprocessEnvironment) -> Vec<PathBuf> {
        let command_path = Path::new(command);
        if command_path.is_absolute() {
            return vec![command_path.to_path_buf()];
        }

        // There is no cwd argument on resolve_executable. Relative paths are
        // therefore ambiguous; only bare names may be searched in PATH.
        if command.is_empty() || command_path.components().count() > 1 {
            return Vec::new();
        }

        // effective_environment already contains the allowlisted ambient
        // PATH. An explicit PATH=None must not fall back to ambient state.
        let Some(path) = Self::environment_value(environment, "PATH") else {
            return Vec::new();
        };
        let mut candidates = Vec::new();
        for directory in std::env::split_paths(&path) {
            // No cwd is part of this operation. Missing/empty/relative PATH
            // entries must not implicitly search the host working directory.
            if !directory.is_absolute() {
                continue;
            }
            candidates.push(directory.join(command_path));
            #[cfg(windows)]
            {
                if command_path.extension().is_none() {
                    let extensions = Self::environment_value(environment, "PATHEXT")
                        .unwrap_or_else(|| OsString::from(".COM;.EXE;.BAT;.CMD"));
                    for extension in extensions.to_string_lossy().split(';') {
                        if !extension.is_empty() {
                            candidates.push(directory.join(format!(
                                "{}{}",
                                command.to_string_lossy(),
                                extension
                            )));
                        }
                    }
                }
            }
        }
        candidates
    }

    fn is_executable(path: &Path) -> bool {
        let Ok(metadata) = fs::metadata(path) else {
            return false;
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
        }
        #[cfg(not(unix))]
        {
            metadata.is_file()
        }
    }

    fn resolve_sync(
        command: &OsStr,
        environment: &SubprocessEnvironment,
    ) -> Result<PathBuf, SubprocessError> {
        for candidate in Self::path_candidates(command, environment) {
            if Self::is_executable(&candidate) {
                // Validate the backing file without replacing the invocation entry.
                // Multicall executables (including BusyBox) interpret argv[0].
                fs::canonicalize(&candidate).map_err(|error| SubprocessError::Spawn {
                    detail: format!("could not validate {}: {error}", candidate.display()),
                })?;
                return Ok(candidate);
            }
        }
        Err(SubprocessError::ExecutableNotFound {
            command: command.to_string_lossy().into_owned(),
        })
    }

    fn invocation_program(path: &Path) -> Result<PathBuf, SubprocessError> {
        if !path.is_absolute() {
            return Err(SubprocessError::InvalidSpec {
                detail: "program must be an absolute resolved executable".into(),
            });
        }
        if !Self::is_executable(path) {
            return Err(SubprocessError::ExecutableNotFound {
                command: path.to_string_lossy().into_owned(),
            });
        }
        fs::canonicalize(path).map_err(|error| SubprocessError::Spawn {
            detail: format!("could not validate {}: {error}", path.display()),
        })?;
        Ok(path.to_path_buf())
    }
}

impl SubprocessExecutor for LocalSubprocessExecutor {
    fn resolve_executable<'a>(
        &'a self,
        command: &'a OsStr,
        env: &'a SubprocessEnvironment,
    ) -> SubprocessFuture<'a, PathBuf> {
        let command = command.to_os_string();
        let environment = Self::effective_environment(env);
        Box::pin(async move {
            self.live_host()?.check_open()?;
            Self::resolve_sync(&command, &environment)
        })
    }

    fn spawn(&self, spec: SubprocessSpec) -> Result<Arc<dyn SubprocessHandle>, SubprocessError> {
        self.spawn_scoped(spec, None)
    }
}

impl LocalSubprocessExecutor {
    fn live_host(&self) -> Result<Arc<host::HostInner>, SubprocessError> {
        self.host.upgrade().ok_or(SubprocessError::Unavailable)
    }
    pub(crate) fn check_available(&self) -> Result<(), SubprocessError> {
        self.live_host()?.check_open()
    }
    pub(crate) async fn retire_scope(&self, scope: &ScopeGate) -> io::Result<()> {
        self.live_host()
            .map_err(io::Error::other)?
            .retire_scope(scope)
            .await
    }
    pub(crate) fn spawn_scoped(
        &self,
        spec: SubprocessSpec,
        scope: Option<Arc<ScopeGate>>,
    ) -> Result<Arc<dyn SubprocessHandle>, SubprocessError> {
        spec.validate()?;
        let host = self.live_host()?;

        if tokio::time::Instant::now()
            .checked_add(spec.termination_grace)
            .is_none()
        {
            return Err(SubprocessError::InvalidSpec {
                detail: "termination_grace exceeds the local monotonic clock range".into(),
            });
        }

        // The contract's spawn method is synchronous while supervision is
        // async. Check the boundary before creating any OS process or task.
        let runtime =
            tokio::runtime::Handle::try_current().map_err(|_| SubprocessError::Spawn {
                detail: "subprocess provider requires a Tokio runtime".into(),
            })?;

        let state = host.reserve(spec.termination_grace, spec.cancellation.clone(), scope)?;
        let mut reservation = host::Reservation {
            state: state.clone(),
            committed: false,
        };
        #[cfg(test)]
        if let Some(barrier) = &state.creation_barrier {
            barrier.enter_and_wait();
        }
        let SubprocessSpec {
            program,
            args,
            cwd,
            env,
            stdin,
            stdout,
            stderr,
            merge_output,
            termination_grace: _,
            cancellation: _,
            on_output,
        } = spec;
        let program = Self::invocation_program(&program)?;
        if !cwd.is_dir() {
            return Err(SubprocessError::Spawn {
                detail: format!("cwd is not an existing directory: {}", cwd.display()),
            });
        }

        if host.owner_has_dropped() {
            return Err(SubprocessError::Unavailable);
        }
        if state.terminate_requested.load(Ordering::Acquire)
            || state.cancellation.is_cancelled()
            || state
                .scope
                .as_ref()
                .is_some_and(|scope| scope.closed.load(Ordering::Acquire))
        {
            return Err(SubprocessError::Cancelled);
        }
        let stdout_limit = capture_limit(&stdout);
        let stderr_limit = capture_limit(&stderr);
        let merged_limit = merge_output.then_some(stdout_limit).flatten();

        let mut command = Command::new(&program);
        command.args(args).current_dir(cwd).env_clear();
        for (key, value) in Self::effective_environment(&env) {
            if let Some(value) = value {
                command.env(key, value);
            }
        }
        let parent_stdin = match &stdin {
            SubprocessStdin::Ignore => {
                command.stdin(std::process::Stdio::null());
                None
            }
            SubprocessStdin::Bytes(_) | SubprocessStdin::BytesIgnoringClosedInput(_) => {
                let (child, parent) = pipe::input().map_err(|error| SubprocessError::Spawn {
                    detail: format!("stdin pipe: {error}"),
                })?;
                command.stdin(child);
                Some(parent)
            }
        };
        let mut stdout_reader = None;
        let mut stderr_reader = None;
        if let Some(limit) = merged_limit {
            let (reader, writer) = pipe::output().map_err(|error| SubprocessError::Spawn {
                detail: format!("merged pipe: {error}"),
            })?;
            let stderr_writer = writer.try_clone().map_err(|error| SubprocessError::Spawn {
                detail: format!("merged writer: {error}"),
            })?;
            #[cfg(test)]
            if let Some(external) = host
                .next_external_writer
                .lock()
                .expect("external writer test hook poisoned")
                .take()
            {
                external.attach(&reader, &writer);
            }
            command.stdout(writer).stderr(stderr_writer);
            stdout_reader = Some((reader, limit));
        } else if let Some(path) = file_output(&stdout) {
            // Direct-to-file output: the child owns the write end, so no
            // parent reader or capture task exists for this stream.
            let file = open_output_file(path)?;
            let clone = file.try_clone().map_err(|error| SubprocessError::Spawn {
                detail: format!("output file clone: {error}"),
            })?;
            command.stdout(file);
            if merge_output {
                command.stderr(clone);
            }
        } else {
            if let Some(limit) = stdout_limit {
                let (reader, writer) = pipe::output().map_err(|error| SubprocessError::Spawn {
                    detail: format!("stdout pipe: {error}"),
                })?;
                command.stdout(writer);
                stdout_reader = Some((reader, limit));
            } else {
                command.stdout(std::process::Stdio::inherit());
            }
            if merge_output {
                command.stderr(std::process::Stdio::from(os_pipe::dup_stdout().map_err(
                    |error| SubprocessError::Spawn {
                        detail: format!("inherited stdout: {error}"),
                    },
                )?));
            } else if let Some(limit) = stderr_limit {
                let (reader, writer) = pipe::output().map_err(|error| SubprocessError::Spawn {
                    detail: format!("stderr pipe: {error}"),
                })?;
                command.stderr(writer);
                stderr_reader = Some((reader, limit));
            } else {
                command.stderr(std::process::Stdio::inherit());
            }
        }
        command.kill_on_drop(true);
        let (child, tree, startup_error) =
            ProcessTree::spawn(&mut command).map_err(|error| SubprocessError::Spawn {
                detail: error.to_string(),
            })?;
        // A Command retains caller-provided Stdio handles for reuse. Drop it
        // now so the parent's merged-pipe writers cannot keep EOF open.
        drop(command);

        #[cfg(test)]
        if let Some(barrier) = &state.registration_barrier {
            barrier.native_created(child.id().unwrap_or(0));
            barrier.enter_and_wait();
        }

        let tree = Arc::new(tree);
        *state.control.lock().expect("range control poisoned") = Some(tree.clone());
        let readers = stdout_reader
            .as_ref()
            .map(|(reader, _)| reader.clone())
            .into_iter()
            .chain(stderr_reader.as_ref().map(|(reader, _)| reader.clone()))
            .collect();
        let writer = parent_stdin.clone();
        let endpoints = Arc::new(IoEndpoints { readers, writer });
        *state.endpoints.lock().expect("range endpoints poisoned") = Some(endpoints.clone());
        let stdout_task = stdout_reader.map(|(reader, limit)| {
            let stop = state.io_stop.clone();
            let on_output = on_output.clone();
            #[cfg(test)]
            let drop_guard = state.io_drop_barrier.clone().map(host::tests::IoDropGuard);
            let task = OwnedTask::new(runtime.spawn(async move {
                #[cfg(test)]
                let _drop_guard = drop_guard;
                read_stream(reader, limit, stop, on_output).await
            }));
            #[cfg(test)]
            let task = task.with_join_barrier(state.io_drop_barrier.clone());
            task
        });
        let stderr_task = stderr_reader.map(|(reader, limit)| {
            let on_output = on_output.clone();
            OwnedTask::new(runtime.spawn(read_stream(
                reader,
                limit,
                state.io_stop.clone(),
                on_output,
            )))
        });
        let (stdin_bytes, tolerate_closed_input) = match stdin {
            SubprocessStdin::Bytes(bytes) => (Some(bytes), false),
            SubprocessStdin::BytesIgnoringClosedInput(bytes) => (Some(bytes), true),
            SubprocessStdin::Ignore => (None, false),
        };
        let stdin_task = match (stdin_bytes, parent_stdin) {
            (Some(bytes), Some(pipe)) => {
                // A range that exits before reading all of its input only closes the pipe; that is
                // the caller's documented `BytesIgnoringClosedInput` case, not a wait failure.
                let stop = state.io_stop.clone();
                let closed = WriterCloser(pipe.clone());
                Some(OwnedTask::new(runtime.spawn(async move {
                    let _closed = closed;
                    tokio::select! { biased;
                        _ = stop.cancelled() => Err("stdin stopped before completion".into()),
                        result = pipe.write_all(&bytes) => match result {
                            Ok(()) => Ok(()),
                            Err(error) if tolerate_closed_input && closed_input(&error) => Ok(()),
                            Err(error) => Err(format!("stdin write failed: {error}")),
                        },
                    }
                })))
            }
            _ => None,
        };
        // These receipts stay with the native range even when the supervisor
        // takes a JoinHandle into a local collector future. Abort is only a
        // request; is_finished becomes true after the IO future actually drops.
        let io_receipts = stdout_task
            .iter()
            .map(|task| task.0.abort_handle())
            .chain(stderr_task.iter().map(|task| task.0.abort_handle()))
            .chain(stdin_task.iter().map(|task| task.0.abort_handle()))
            .collect();
        *state.resources.lock().expect("range resources poisoned") =
            Some(Arc::new(tokio::sync::Mutex::new(Some(RangeResources {
                child,
                tree,
                endpoints,
                io_receipts,
                stdout_task,
                stderr_task,
                stdin_task,
            }))));
        *state.release.lock().expect("range receipt poisoned") = ReleaseState::Owned;
        reservation.committed = true;
        if let Some(detail) = &startup_error {
            state.cleanup_failed(detail);
            state.request_termination();
        }
        let guard = SupervisorGuard {
            state: state.clone(),
            finished: false,
        };
        let worker = runtime.spawn(supervise(
            state.clone(),
            guard,
            host.config.post_kill_confirmation_timeout,
        ));
        host.register_worker(state.id, worker);
        host.changed();
        if host.owner_has_dropped() {
            state.owner_dropped();
        } else if host.check_open().is_err() {
            state.request_termination();
        }
        if let Some(detail) = startup_error {
            return Err(SubprocessError::Spawn { detail });
        }
        Ok(Arc::new(ProcessHandle {
            call: state.call.clone(),
            state: Arc::downgrade(&state),
        }))
    }
}

fn capture_limit(mode: &SubprocessOutputMode) -> Option<usize> {
    match mode {
        SubprocessOutputMode::Inherit | SubprocessOutputMode::File { .. } => None,
        SubprocessOutputMode::Capture { max_bytes } => Some(*max_bytes),
    }
}

/// The file both streams share when the request asks for direct-to-file output.
///
/// Validation already guarantees the only supported shapes: stdout is a file,
/// and stderr is either merged into it or captured/inherited on its own.
fn file_output(stdout: &SubprocessOutputMode) -> Option<&std::path::Path> {
    match stdout {
        SubprocessOutputMode::File { path } => Some(path.as_path()),
        _ => None,
    }
}

fn open_output_file(path: &std::path::Path) -> Result<std::fs::File, SubprocessError> {
    // Open for ordinary writes and position at the end, rather than using
    // `append(true)`: on Windows that maps to FILE_APPEND_DATA, which some
    // child runtimes (notably MSYS-based shells) reject as a standard handle.
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
        .map_err(|error| SubprocessError::Spawn {
            detail: format!("output file {}: {error}", path.display()),
        })?;
    use std::io::Seek;
    file.seek(std::io::SeekFrom::End(0))
        .map_err(|error| SubprocessError::Spawn {
            detail: format!("output file {}: {error}", path.display()),
        })?;
    Ok(file)
}

fn remove_environment_key(environment: &mut SubprocessEnvironment, key: &OsStr) {
    #[cfg(windows)]
    let normalized = key.to_string_lossy().to_ascii_lowercase();
    environment.retain(|candidate, _| {
        #[cfg(windows)]
        {
            candidate.to_string_lossy().to_ascii_lowercase() != normalized
        }
        #[cfg(not(windows))]
        {
            candidate != key
        }
    });
}

struct TailCapture {
    limit: usize,
    bytes: Vec<u8>,
    total_bytes: u64,
}

impl TailCapture {
    fn new(limit: usize) -> Self {
        Self {
            limit,
            bytes: Vec::with_capacity(limit.min(16 * 1024)),
            total_bytes: 0,
        }
    }

    fn append(&mut self, bytes: &[u8]) {
        self.total_bytes = self.total_bytes.saturating_add(bytes.len() as u64);
        if bytes.len() >= self.limit {
            self.bytes.clear();
            self.bytes
                .extend_from_slice(&bytes[bytes.len() - self.limit..]);
            return;
        }
        let required = self.bytes.len().saturating_add(bytes.len());
        if required > self.limit {
            self.bytes.drain(..required - self.limit);
        }
        self.bytes.extend_from_slice(bytes);
    }

    fn finish(self) -> CapturedStream {
        CapturedStream {
            bytes: self.bytes,
            truncated: self.total_bytes > self.limit as u64,
            total_bytes: self.total_bytes,
        }
    }
}

struct ReaderCloser(Arc<pipe::Reader>);
impl Drop for ReaderCloser {
    fn drop(&mut self) {
        self.0.close();
    }
}
struct WriterCloser(Arc<pipe::Writer>);
impl Drop for WriterCloser {
    fn drop(&mut self) {
        self.0.close();
    }
}

async fn read_stream(
    stream: Arc<pipe::Reader>,
    limit: usize,
    stop: Arc<IoStop>,
    on_output: Option<Arc<dyn Fn(&[u8]) + Send + Sync>>,
) -> Result<CapturedStream, String> {
    let _closed = ReaderCloser(stream.clone());
    let mut capture = TailCapture::new(limit);
    let mut buffer = [0_u8; 16 * 1024];
    loop {
        match tokio::select! { biased; _=stop.cancelled()=>return Err("output stopped before EOF".into()), result=stream.read(&mut buffer)=>result }
        {
            Ok(0) => return Ok(capture.finish()),
            Ok(read) => {
                if let Some(on_output) = &on_output {
                    on_output(&buffer[..read]);
                }
                capture.append(&buffer[..read]);
            }
            Err(error) => return Err(error.to_string()),
        }
    }
}

struct OwnedTask<T>(
    JoinHandle<T>,
    #[cfg(test)] Option<Arc<host::tests::IoDropBarrier>>,
);
impl<T> OwnedTask<T> {
    fn new(handle: JoinHandle<T>) -> Self {
        Self(
            handle,
            #[cfg(test)]
            None,
        )
    }
    #[cfg(test)]
    fn with_join_barrier(mut self, barrier: Option<Arc<host::tests::IoDropBarrier>>) -> Self {
        self.1 = barrier;
        self
    }
    #[cfg(test)]
    fn join_started(&self) {
        if let Some(barrier) = &self.1 {
            barrier.join_started();
        }
    }
}
impl<T> Drop for OwnedTask<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}
type CaptureTask = OwnedTask<Result<CapturedStream, String>>;
type StdinTask = OwnedTask<Result<(), String>>;
struct RangeResources {
    child: Child,
    tree: Arc<ProcessTree>,
    endpoints: Arc<IoEndpoints>,
    io_receipts: Vec<tokio::task::AbortHandle>,
    stdout_task: Option<CaptureTask>,
    stderr_task: Option<CaptureTask>,
    stdin_task: Option<StdinTask>,
}
struct IoEndpoints {
    readers: Vec<Arc<pipe::Reader>>,
    writer: Option<Arc<pipe::Writer>>,
}
impl IoEndpoints {
    fn close(&self) {
        for reader in &self.readers {
            reader.close();
        }
        if let Some(writer) = &self.writer {
            writer.close();
        }
    }
}
#[derive(Clone)]
enum ReleaseState {
    Reserved,
    Owned,
    Released,
    Unconfirmed(String),
}
struct IoStop {
    stopped: AtomicBool,
    changed: Notify,
}
impl IoStop {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            stopped: AtomicBool::new(false),
            changed: Notify::new(),
        })
    }
    fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        self.changed.notify_waiters();
    }
    async fn cancelled(&self) {
        loop {
            let notified = self.changed.notified();
            if self.stopped.load(Ordering::Acquire) {
                return;
            }
            notified.await;
        }
    }
}
struct CallState {
    result: Mutex<Option<Result<SubprocessOutcome, SubprocessError>>>,
    terminate_error: Mutex<Option<String>>,
    completion: Notify,
}
impl CallState {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            result: Mutex::new(None),
            terminate_error: Mutex::new(None),
            completion: Notify::new(),
        })
    }
    fn complete(&self, result: Result<SubprocessOutcome, SubprocessError>) {
        let mut slot = self.result.lock().expect("subprocess result poisoned");
        if slot.is_none() {
            *slot = Some(result);
            drop(slot);
            self.completion.notify_waiters();
        }
    }
    fn result(&self) -> Option<Result<SubprocessOutcome, SubprocessError>> {
        self.result
            .lock()
            .expect("subprocess result poisoned")
            .clone()
    }
    async fn wait(&self) -> Result<SubprocessOutcome, SubprocessError> {
        loop {
            let notified = self.completion.notified();
            if let Some(result) = self.result() {
                return result;
            }
            notified.await;
        }
    }
}
struct ProcessState {
    id: u64,
    host: Weak<host::HostInner>,
    scope: Option<Arc<ScopeGate>>,
    call: Arc<CallState>,
    release: Mutex<ReleaseState>,
    resources: Mutex<Option<Arc<tokio::sync::Mutex<Option<RangeResources>>>>>,
    // Stop/Drop reaches the real parent endpoints without taking the async
    // resource mutex, which the supervisor holds across child and IO awaits.
    endpoints: Mutex<Option<Arc<IoEndpoints>>>,
    control: Mutex<Option<Arc<ProcessTree>>>,
    terminate_requested: AtomicBool,
    terminate_signal: Notify,
    termination_grace: Duration,
    cancellation: core_contracts::CancellationToken,
    io_stop: Arc<IoStop>,
    failure_recorded: AtomicBool,
    #[cfg(test)]
    release_barrier: Option<Arc<host::tests::ReleaseBarrier>>,
    #[cfg(test)]
    creation_barrier: Option<Arc<host::tests::CreationBarrier>>,
    #[cfg(test)]
    registration_barrier: Option<Arc<host::tests::CreationBarrier>>,
    #[cfg(test)]
    io_drop_barrier: Option<Arc<host::tests::IoDropBarrier>>,
}
impl ProcessState {
    fn new(
        id: u64,
        host: Weak<host::HostInner>,
        termination_grace: Duration,
        cancellation: core_contracts::CancellationToken,
        scope: Option<Arc<ScopeGate>>,
    ) -> Self {
        #[cfg(test)]
        let release_barrier = host.upgrade().and_then(|owner| {
            owner
                .next_release_barrier
                .lock()
                .expect("test release barrier poisoned")
                .take()
        });
        #[cfg(test)]
        let creation_barrier = host.upgrade().and_then(|owner| {
            owner
                .next_creation_barrier
                .lock()
                .expect("test creation barrier poisoned")
                .take()
        });
        #[cfg(test)]
        let registration_barrier = host.upgrade().and_then(|owner| {
            owner
                .next_registration_barrier
                .lock()
                .expect("test registration barrier poisoned")
                .take()
        });
        #[cfg(test)]
        let io_drop_barrier = host.upgrade().and_then(|owner| {
            owner
                .next_io_drop_barrier
                .lock()
                .expect("test IO drop barrier poisoned")
                .take()
        });
        Self {
            id,
            host,
            scope,
            call: CallState::new(),
            release: Mutex::new(ReleaseState::Reserved),
            resources: Mutex::new(None),
            endpoints: Mutex::new(None),
            control: Mutex::new(None),
            terminate_requested: AtomicBool::new(false),
            terminate_signal: Notify::new(),
            termination_grace,
            cancellation,
            io_stop: IoStop::new(),
            failure_recorded: AtomicBool::new(false),
            #[cfg(test)]
            release_barrier,
            #[cfg(test)]
            creation_barrier,
            #[cfg(test)]
            registration_barrier,
            #[cfg(test)]
            io_drop_barrier,
        }
    }
    fn request_termination(&self) {
        self.terminate_requested.store(true, Ordering::Release);
        self.terminate_signal.notify_one();
    }
    fn cleanup_failed(&self, detail: &str) {
        self.call
            .terminate_error
            .lock()
            .expect("termination receipt poisoned")
            .get_or_insert_with(|| detail.to_owned());
        if !self.failure_recorded.swap(true, Ordering::AcqRel) {
            if let Some(scope) = &self.scope {
                scope.failed(detail);
            }
            if let Some(host) = self.host.upgrade() {
                host.failure(detail);
            }
        }
        self.call.complete(Err(SubprocessError::Wait {
            detail: format!("process cleanup failed: {detail}"),
        }));
    }
    fn unconfirmed(&self, detail: &str) {
        self.cleanup_failed(detail);
        *self.release.lock().expect("range receipt poisoned") =
            ReleaseState::Unconfirmed(detail.into());
        if let Some(host) = self.host.upgrade() {
            host.changed();
        }
    }
    fn no_process_created(&self) {
        *self.release.lock().expect("range receipt poisoned") = ReleaseState::Released;
        if let Some(host) = self.host.upgrade() {
            host.released(self);
        }
    }
    fn released(&self) {
        *self.release.lock().expect("range receipt poisoned") = ReleaseState::Released;
        if let Some(host) = self.host.upgrade() {
            host.released(self);
        }
    }
    fn owner_dropped(&self) {
        self.stop_io();
        let control = self.control.lock().expect("range control poisoned").clone();
        if let Some(control) = control {
            let _ = control.force();
        }
        self.unconfirmed("explicit host owner dropped before resource-release proof");
        self.call.complete(Err(SubprocessError::Unavailable));
    }
    fn stop_io(&self) {
        self.io_stop.stop();
        let endpoints = self
            .endpoints
            .lock()
            .expect("range endpoints poisoned")
            .clone();
        if let Some(endpoints) = endpoints {
            endpoints.close();
        }
    }
    fn recheck_unconfirmed(&self) {
        if !matches!(
            *self.release.lock().expect("range receipt poisoned"),
            ReleaseState::Unconfirmed(_)
        ) {
            return;
        }
        let owner = self
            .resources
            .lock()
            .expect("range resources poisoned")
            .clone();
        let Some(owner) = owner else {
            return;
        };
        // Never wait on a supervisor or OS-creation call while observing cleanup.
        let Ok(mut held) = owner.try_lock() else {
            return;
        };
        let Some(resources) = held.as_mut() else {
            return;
        };
        let tasks_finished = resources
            .io_receipts
            .iter()
            .all(tokio::task::AbortHandle::is_finished);
        if !tasks_finished {
            return;
        }
        if !matches!(resources.child.try_wait(), Ok(Some(_))) {
            return;
        }
        match resources.tree.confirmed() {
            Ok(true) => {}
            Ok(false) => return,
            Err(detail) => {
                self.cleanup_failed(&detail);
                return;
            }
        }
        resources.endpoints.close();
        resources.tree.disarm();
        // Drop the actual child/Job/IO owners before giving back admission.
        drop(held.take());
        drop(held);
        self.resources
            .lock()
            .expect("range resources poisoned")
            .take();
        self.control.lock().expect("range control poisoned").take();
        self.endpoints
            .lock()
            .expect("range endpoints poisoned")
            .take();
        self.released();
    }
}
struct ProcessHandle {
    call: Arc<CallState>,
    state: Weak<ProcessState>,
}
impl SubprocessHandle for ProcessHandle {
    fn wait(&self) -> SubprocessFuture<'_, SubprocessOutcome> {
        Box::pin(self.call.wait())
    }
    fn terminate(&self) -> SubprocessFuture<'_, ()> {
        Box::pin(async move {
            if let Some(state) = self.state.upgrade() {
                state.request_termination();
            }
            let result = self.call.wait().await;
            if let Some(detail) = self
                .call
                .terminate_error
                .lock()
                .expect("termination receipt poisoned")
                .clone()
            {
                return Err(SubprocessError::Terminate { detail });
            }
            result.map(|_| ())
        })
    }
}
struct SupervisorGuard {
    state: Arc<ProcessState>,
    finished: bool,
}
impl Drop for SupervisorGuard {
    fn drop(&mut self) {
        if !self.finished {
            self.state.stop_io();
            let control = self
                .state
                .control
                .lock()
                .expect("range control poisoned")
                .clone();
            if let Some(control) = control {
                let _ = control.force();
            }
            self.state
                .unconfirmed("supervisor stopped before resource-release proof");
        }
    }
}
async fn supervise(
    state: Arc<ProcessState>,
    mut supervisor: SupervisorGuard,
    confirmation: Duration,
) {
    let resource_owner = state
        .resources
        .lock()
        .expect("range resources poisoned")
        .as_ref()
        .expect("resources registered before worker")
        .clone();
    let mut held = resource_owner.lock().await;
    let (result, unconfirmed) = {
        let resources = held.as_mut().expect("live range resources");
        let RangeResources {
            child,
            tree,
            stdout_task,
            stderr_task,
            stdin_task,
            ..
        } = resources;
        let mut terminated = false;
        let mut unconfirmed = None;
        let status = loop {
            // Record process-creation notifications while the root still runs;
            // a naturally short-lived descendant can disappear before root EOF.
            let _ = tree.observe();
            if state.cancellation.is_cancelled()
                || state.terminate_requested.load(Ordering::Acquire)
            {
                terminated = true;
                match tree
                    .terminate(child, state.termination_grace, confirmation)
                    .await
                {
                    Ok(status) => break Ok(status),
                    Err(detail) => {
                        state.cleanup_failed(&detail);
                        let _ = tree.force();
                        let _ = child.start_kill();
                        unconfirmed = Some(detail);
                        break tokio::time::timeout(confirmation, child.wait())
                            .await
                            .unwrap_or_else(|_| Err(io::Error::other("root exit unconfirmed")));
                    }
                }
            }
            tokio::select! { result=child.wait()=>break result, _=state.terminate_signal.notified()=>{}, _=tokio::time::sleep(Duration::from_millis(10))=>{} }
        };
        if let Err(error) = &status {
            let detail = error.to_string();
            state.cleanup_failed(&detail);
            let _ = tree.force();
            let _ = child.start_kill();
            unconfirmed = Some(detail);
        }
        let collectors = async {
            tokio::join!(
                join_capture(stdout_task),
                join_capture(stderr_task),
                join_stdin(stdin_task)
            )
        };
        tokio::pin!(collectors);
        let mut collected = None;
        let mut stopping_started = terminated.then(tokio::time::Instant::now);
        let mut native_confirmation_started = None;
        loop {
            let _ = tree.observe();
            if !terminated
                && (state.cancellation.is_cancelled()
                    || state.terminate_requested.load(Ordering::Acquire))
            {
                terminated = true;
                stopping_started = Some(tokio::time::Instant::now());
                if let Err(detail) = tree
                    .terminate(child, state.termination_grace, confirmation)
                    .await
                {
                    state.cleanup_failed(&detail);
                    let _ = tree.force();
                    let _ = child.start_kill();
                    unconfirmed = Some(detail);
                }
            }
            if unconfirmed.is_some()
                || stopping_started.is_some_and(|started| started.elapsed() >= confirmation)
            {
                state.stop_io();
            }
            if collected.is_some() {
                if unconfirmed.is_some() {
                    break;
                }
                match tree.running() {
                    Ok(false) => match tree.confirmed() {
                        Ok(true) => break,
                        Ok(false) => {
                            let started = native_confirmation_started
                                .get_or_insert_with(tokio::time::Instant::now);
                            if started.elapsed() >= confirmation {
                                let detail = tree.confirmation_detail();
                                state.cleanup_failed(&detail);
                                unconfirmed = Some(detail);
                                break;
                            }
                        }
                        Err(detail) => {
                            state.cleanup_failed(&detail);
                            let _ = tree.force();
                            unconfirmed = Some(detail);
                            break;
                        }
                    },
                    Ok(true) => {}
                    Err(detail) => {
                        state.cleanup_failed(&detail);
                        let _ = tree.force();
                        unconfirmed = Some(detail);
                        state.stop_io();
                        break;
                    }
                }
            }
            tokio::select! { output=&mut collectors, if collected.is_none()=>collected=Some(output), _=state.terminate_signal.notified()=>{}, _=tokio::time::sleep(Duration::from_millis(10))=>{} }
        }
        let (stdout, stderr, stdin) =
            collected.expect("collectors complete before local IO release");
        let result = match (status, stdout, stderr, stdin) {
            (Ok(status), Ok(stdout), Ok(stderr), Ok(())) => Ok(SubprocessOutcome {
                exit_code: status.code(),
                signal: exit_signal(&status),
                stdout,
                stderr,
            }),
            (Err(error), _, _, _) => Err(SubprocessError::Wait {
                detail: error.to_string(),
            }),
            (_, Err(detail), _, _) | (_, _, Err(detail), _) | (_, _, _, Err(detail)) => {
                Err(SubprocessError::Wait { detail })
            }
        };
        #[cfg(test)]
        if let Some(barrier) = &state.release_barrier {
            if let Some(detail) = barrier.cleanup_error {
                state.cleanup_failed(detail);
            } else if let Err(error) = &result {
                state.call.complete(Err(error.clone()));
            }
            barrier.wait_release().await;
        }
        // All IO futures ended; close the actual host-owned endpoints, not receipts.
        resources.endpoints.close();
        if unconfirmed.is_none() {
            tree.disarm();
        }
        (result, unconfirmed)
    };
    drop(held);
    if let Some(detail) = unconfirmed {
        state.unconfirmed(&detail);
        supervisor.finished = true;
        return;
    }
    drop(resource_owner);
    state
        .resources
        .lock()
        .expect("range resources poisoned")
        .take();
    state.control.lock().expect("range control poisoned").take();
    state
        .endpoints
        .lock()
        .expect("range endpoints poisoned")
        .take();
    supervisor.finished = true;
    state.released();
    state.call.complete(result);
}
async fn join_capture(task: &mut Option<CaptureTask>) -> Result<CapturedStream, String> {
    match task.take() {
        None => Ok(CapturedStream::default()),
        Some(mut task) => {
            #[cfg(test)]
            task.join_started();
            (&mut task.0)
                .await
                .map_err(|error| format!("output collector failed: {error}"))?
        }
    }
}
/// A closed input pipe means the range stopped reading; it is only tolerated when the caller
/// explicitly accepts that outcome.
fn closed_input(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::ConnectionReset
    )
}

async fn join_stdin(task: &mut Option<StdinTask>) -> Result<(), String> {
    match task.take() {
        None => Ok(()),
        Some(mut task) => (&mut task.0)
            .await
            .map_err(|error| format!("stdin writer failed: {error}"))?,
    }
}
#[cfg(unix)]
fn exit_signal(status: &std::process::ExitStatus) -> Option<String> {
    use std::os::unix::process::ExitStatusExt;
    status.signal().map(|signal| format!("SIG{signal}"))
}
#[cfg(not(unix))]
fn exit_signal(_: &std::process::ExitStatus) -> Option<String> {
    None
}

#[cfg(all(test, unix))]
#[path = "../tests/unit/executor/invocation_path.rs"]
mod invocation_path_tests;
