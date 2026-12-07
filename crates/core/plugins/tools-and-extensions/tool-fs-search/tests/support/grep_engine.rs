#![allow(dead_code)]
use crate::runtime_support;
use codeagent_plugin_local_subprocess_executor::*;
use codeagent_plugin_tool_fs_search::{
    GrepEngine, GrepEngineOptions, GrepEngineOutput, GrepMode, GrepQuery, KiaFileDecision,
    KiaFileInterceptor, KiaFileMatch, KiaFileVerdict, KiaFilesFuture, KiaFilesRequest,
};
use cordis_plugin_sdk::*;
use core_contracts::*;
use fs_contracts::*;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use subprocess_contracts::{SubprocessEnvironment, SubprocessExecutorService};
use tool_execution_contracts::*;

/// Denies exactly the protected paths, counting every admission.
pub struct Kia {
    denied: Mutex<Vec<PathBuf>>,
    pub calls: AtomicUsize,
    pub checked: AtomicUsize,
}
impl Kia {
    pub fn new() -> Self {
        Self {
            denied: Mutex::new(Vec::new()),
            calls: AtomicUsize::new(0),
            checked: AtomicUsize::new(0),
        }
    }
    pub fn protect(&self, path: impl AsRef<Path>) {
        self.denied
            .lock()
            .unwrap()
            .push(path.as_ref().to_path_buf());
    }
}
impl KiaFileInterceptor for Kia {
    fn intercept_files(&self, request: KiaFilesRequest) -> KiaFilesFuture<'_> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.checked
            .fetch_add(request.files.len(), Ordering::SeqCst);
        let denied = self.denied.lock().unwrap().clone();
        Box::pin(async move {
            let decisions = request
                .files
                .into_iter()
                .enumerate()
                .map(|(index, path)| KiaFileDecision {
                    input_index: index,
                    verdict: if denied.contains(&path) {
                        KiaFileVerdict::Deny {
                            source: KiaFileMatch::Registered,
                        }
                    } else {
                        KiaFileVerdict::Pass
                    },
                    path,
                })
                .collect();
            Ok(decisions)
        })
    }
}

#[derive(Clone, Copy)]
pub enum Fault {
    Delete,
    Error(FsErrorCode),
    NoTime,
}

#[derive(Default)]
struct MetadataFaults {
    by_path: HashMap<PathBuf, Fault>,
    observed: Vec<PathBuf>,
}

/// On-disk read-only FileStore: resolve, stat and read; no writes.
pub struct DiskFs {
    metadata_faults: Mutex<Option<MetadataFaults>>,
    pub stats: AtomicUsize,
    pub retired: AtomicBool,
    pub gate: Mutex<Option<Arc<tokio::sync::Notify>>>,
}
impl DiskFs {
    pub fn new() -> Self {
        Self {
            metadata_faults: Mutex::new(None),
            stats: AtomicUsize::new(0),
            retired: AtomicBool::new(false),
            gate: Mutex::new(None),
        }
    }
    pub fn inject_metadata_faults(&self, faults: impl IntoIterator<Item = (PathBuf, Fault)>) {
        *self.metadata_faults.lock().unwrap() = Some(MetadataFaults {
            by_path: faults.into_iter().collect(),
            observed: Vec::new(),
        });
    }
    pub fn observed_paths(&self) -> Vec<PathBuf> {
        self.metadata_faults
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .observed
            .clone()
    }
}
impl FileStore for DiskFs {
    fn process_path(&self, target: &FsTarget) -> PathBuf {
        target.key().as_path().to_owned()
    }
    fn process_path_from_host_path(&self, path: &Path) -> Option<PathBuf> {
        path.is_absolute().then(|| path.to_owned())
    }
    fn file_url(&self, target: &FsTarget) -> Result<Url, FsError> {
        Url::from_file_path(self.process_path(target))
            .map_err(|_| FsError::new(FsErrorCode::IoError, "invalid file URL"))
    }
    fn contains(&self, parent: &FsTarget, child: &FsTarget) -> bool {
        child.key().as_path().starts_with(parent.key().as_path())
    }
    fn lstat<'a>(
        &'a self,
        _path: &'a Path,
        _cwd: Option<&'a Path>,
        _signal: &'a CancellationToken,
    ) -> FsFuture<'a, Option<FsPathStat>> {
        panic!("unexpected lstat call in DiskFs fixture")
    }
    fn list_dir<'a>(
        &'a self,
        _target: &'a FsTarget,
        _signal: &'a CancellationToken,
    ) -> FsFuture<'a, Vec<FsDirEntry>> {
        panic!("unexpected list_dir call in DiskFs fixture")
    }
    fn read_byte_range<'a>(
        &'a self,
        _target: &'a FsTarget,
        _offset: u64,
        _length: u64,
        _signal: &'a CancellationToken,
    ) -> FsFuture<'a, Vec<u8>> {
        panic!("unexpected read_byte_range call in DiskFs fixture")
    }
    fn stream_text<'a>(
        &'a self,
        _target: &'a FsTarget,
        _signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsTextStream> {
        panic!("unexpected stream_text call in DiskFs fixture")
    }
    fn edit_text<'a>(
        &'a self,
        _target: &'a FsTarget,
        _edit: &'a FsEditRequest,
        _guard: FsMutationGuard,
        _signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsEditOutcome> {
        panic!("unexpected edit_text call in DiskFs fixture")
    }
    fn patch_text<'a>(
        &'a self,
        _target: &'a FsTarget,
        _hunks: &'a [FsPatchHunk],
        _guard: FsMutationGuard,
        _signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsEditOutcome> {
        panic!("unexpected patch_text call in DiskFs fixture")
    }
    fn delete_file<'a>(
        &'a self,
        _target: &'a FsTarget,
        _guard: FsMutationGuard,
        _signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsDeleteOutcome> {
        panic!("unexpected delete_file call in DiskFs fixture")
    }
    fn move_file<'a>(
        &'a self,
        _src: &'a FsTarget,
        _dst: &'a FsTarget,
        _options: &'a FsMoveOptions,
        _signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsMoveOutcome> {
        panic!("unexpected move_file call in DiskFs fixture")
    }
    fn watch<'a>(
        &'a self,
        _target: &'a FsTarget,
        _changed: FsWatchCallback,
        _signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsWatchHandle> {
        panic!("unexpected watch call in DiskFs fixture")
    }

    fn resolve<'a>(
        &'a self,
        path: &'a Path,
        _cwd: Option<&'a Path>,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsTarget> {
        Box::pin(async move {
            if signal.is_cancelled() {
                return Err(FsError::new(FsErrorCode::Aborted, "cancelled"));
            }
            Ok(FsTarget::new(
                FsTargetKey::new(path.to_path_buf()),
                path.to_path_buf(),
            ))
        })
    }
    fn stat<'a>(
        &'a self,
        target: &'a FsTarget,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, Option<FsStat>> {
        self.stats.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            let gate = self.gate.lock().unwrap().clone();
            if let Some(gate) = gate {
                gate.notified().await;
            }
            if self.retired.load(Ordering::SeqCst) {
                return Err(FsError::new(FsErrorCode::Unavailable, "retired"));
            }
            if signal.is_cancelled() {
                return Err(FsError::new(FsErrorCode::Aborted, "cancelled"));
            }
            let fault = self
                .metadata_faults
                .lock()
                .unwrap()
                .as_mut()
                .and_then(|state| {
                    state.observed.push(target.display_path().to_owned());
                    state.by_path.get(target.display_path()).copied()
                });
            match fault {
                Some(Fault::Delete) => std::fs::remove_file(target.display_path()).unwrap(),
                Some(Fault::Error(code)) => {
                    return Err(FsError::new(code, "injected metadata error"));
                }
                _ => {}
            }
            let metadata = match std::fs::metadata(target.display_path()) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(error) => {
                    return Err(FsError::new(FsErrorCode::Unavailable, error.to_string()));
                }
            };
            Ok(Some(FsStat {
                version: FsVersion::new(format!("{}", metadata.len())),
                kind: if metadata.is_dir() {
                    FsEntryType::Directory
                } else {
                    FsEntryType::File
                },
                size: metadata.len(),
                modified: if matches!(fault, Some(Fault::NoTime)) {
                    None
                } else {
                    metadata.modified().ok()
                },
            }))
        })
    }
    fn read_text<'a>(
        &'a self,
        target: &'a FsTarget,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsTextRead> {
        Box::pin(async move {
            if signal.is_cancelled() {
                return Err(FsError::new(FsErrorCode::Aborted, "cancelled"));
            }
            match std::fs::read_to_string(target.display_path()) {
                Ok(text) => Ok(FsTextRead {
                    text,
                    version: FsVersion::new("0"),
                }),
                Err(error) => Err(FsError::new(
                    if error.kind() == std::io::ErrorKind::NotFound {
                        FsErrorCode::NotFound
                    } else {
                        FsErrorCode::Unavailable
                    },
                    error.to_string(),
                )),
            }
        })
    }
    fn read_bytes<'a>(
        &'a self,
        target: &'a FsTarget,
        max_bytes: u64,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, Vec<u8>> {
        Box::pin(async move {
            if signal.is_cancelled() {
                return Err(FsError::new(FsErrorCode::Aborted, "cancelled"));
            }
            let bytes = std::fs::read(target.display_path())
                .map_err(|error| FsError::new(FsErrorCode::Unavailable, error.to_string()))?;
            if bytes.len() as u64 > max_bytes {
                return Err(FsError::new(FsErrorCode::TooLarge, "limit"));
            }
            Ok(bytes)
        })
    }
    fn write_text<'a>(
        &'a self,
        _target: &'a FsTarget,
        _content: &'a str,
        _intent: FsWriteIntent,
        _signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsWriteOutcome> {
        Box::pin(async move {
            Err(FsError::new(
                FsErrorCode::PermissionDenied,
                "search fixture is read-only",
            ))
        })
    }
}

struct GenerationOwner;
impl Plugin for GenerationOwner {
    type Config = Arc<Mutex<Option<GenerationCancellation>>>;
    type Input = Self::Config;
    type PrepareError = std::convert::Infallible;
    type ApplyError = ResourceError;
    fn name(&self) -> &str {
        "tests.grep.component.owner"
    }
    fn prepare(&self, c: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(c)
    }
    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(
        &self,
        context: PluginRunContext,
        sink: &Self::Input,
    ) -> Result<(), ResourceError> {
        *sink.lock().unwrap() = Some(context.cancellation());
        Ok(())
    }
}
struct ProvideFs;
impl Plugin for ProvideFs {
    type Config = Arc<DiskFs>;
    type Input = Arc<DiskFs>;
    type PrepareError = std::convert::Infallible;
    type ApplyError = ResourceError;
    fn name(&self) -> &str {
        "test.search-fs-provider"
    }
    fn prepare(&self, input: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(input)
    }
    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(
        &self,
        context: PluginRunContext,
        input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        context.provide(Arc::new(FileSystemService::from_shared(input.clone())))?;
        Ok(())
    }
}

pub struct Fixture {
    pub root: tempfile::TempDir,
    pub main: PathBuf,
    pub runtime: Runtime,
    pub native: LocalSubprocessHost,
    pub native_fiber: FiberHandle,
    pub fs_fiber: FiberHandle,
    pub fs: Arc<DiskFs>,
    pub files: Arc<FileSystemService>,
    pub subprocess: Arc<SubprocessExecutorService>,
    pub kia: Arc<Kia>,
    pub generation: GenerationCancellation,
    pub engine: GrepEngine,
    pub options: GrepEngineOptions,
}
impl Fixture {
    pub async fn new() -> Self {
        Self::configured(|_| {}, Duration::from_secs(20)).await
    }
    pub async fn configured(
        adjust: impl FnOnce(&mut GrepEngineOptions),
        timeout: Duration,
    ) -> Self {
        let root = tempfile::tempdir().unwrap();
        let main = root.path().join("main");
        std::fs::create_dir(&main).unwrap();
        let native = LocalSubprocessHost::new(LocalSubprocessHostConfig {
            capacity: std::num::NonZeroUsize::new(8).unwrap(),
            retirement_observation_timeout: Duration::from_secs(3),
            post_kill_confirmation_timeout: Duration::from_secs(2),
        })
        .unwrap();
        let runtime = Runtime::new(tokio::runtime::Handle::current());
        let native_fiber = runtime
            .context()
            .plugin(LocalSubprocessExecutorPlugin, native.executor())
            .await
            .unwrap();
        let fs = Arc::new(DiskFs::new());
        let fs_fiber = runtime
            .context()
            .plugin(ProvideFs, fs.clone())
            .await
            .unwrap();
        let sink = Arc::new(Mutex::new(None));
        let _owner = runtime
            .context()
            .plugin(GenerationOwner, sink.clone())
            .await
            .unwrap();
        let generation = sink.lock().unwrap().clone().unwrap();
        let subprocess =
            runtime_support::lookup::<SubprocessExecutorService>(&runtime.context()).unwrap();
        let kia = Arc::new(Kia::new());
        let program = std::env::var_os("CODEAGENT_TEST_RG").unwrap_or_else(|| "rg".into());
        let mut environment = SubprocessEnvironment::new();
        if let Some(path) = std::env::var_os("PATH") {
            environment.insert("PATH".into(), Some(path));
        }
        let mut options = GrepEngineOptions {
            program,
            environment,
            main_cwd: main.clone(),
            follow: false,
            timeout,
            termination_grace: Duration::from_millis(40),
            capture_bytes: std::num::NonZeroUsize::new(1_048_576).unwrap(),
            max_input_bytes: std::num::NonZeroUsize::new(32_768).unwrap(),
        };
        adjust(&mut options);
        let engine = GrepEngine::new(
            options.clone(),
            subprocess.clone(),
            kia.clone(),
            runtime_support::lookup::<FileSystemService>(&runtime.context()).unwrap(),
        )
        .unwrap();
        let files = runtime_support::lookup::<FileSystemService>(&runtime.context()).unwrap();
        Self {
            root,
            main,
            runtime,
            native,
            native_fiber,
            fs_fiber,
            fs,
            files,
            subprocess,
            kia,
            generation,
            engine,
            options,
        }
    }
    pub fn file(&self, path: &str, text: &str) -> PathBuf {
        let p = self.root.path().join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, text).unwrap();
        p
    }
    pub fn protect(&self, path: impl AsRef<Path>) {
        self.kia.protect(path);
    }
    pub fn query(&self, path: PathBuf, mode: GrepMode) -> GrepQuery {
        GrepQuery {
            pattern: "hit".into(),
            path,
            mode,
        }
    }
    pub fn configured_engine(&self, options: GrepEngineOptions) -> GrepEngine {
        GrepEngine::new(
            options,
            self.subprocess.clone(),
            self.kia.clone(),
            runtime_support::lookup::<FileSystemService>(&self.runtime.context()).unwrap(),
        )
        .unwrap()
    }
    pub fn context(&self) -> ToolCallContext {
        let mut request = CallContext::new(
            "request".into(),
            "trace".into(),
            Instant::now() + Duration::from_secs(20),
            "subject".into(),
        );
        request.session_id = Some("session".into());
        let authority = ToolAuthority::new();
        let access = ToolAccessPolicy::new(
            authority
                .caller("caller".into(), "session".into(), vec![])
                .unwrap(),
            authority.root_scope(),
            None,
            Default::default(),
        )
        .unwrap();
        ToolCallContext::new(request, access).unwrap()
    }
    pub async fn run(&self, q: GrepQuery) -> Result<GrepEngineOutput, ToolRuntimeError> {
        self.engine
            .execute(q, &self.context(), &self.generation)
            .await
    }
    pub async fn occupied(&self) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while self.native.snapshot().occupied == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    }
    pub async fn idle(&self) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while self.native.snapshot().occupied != 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    }
    pub async fn close(self) {
        assert!(
            self.fs_fiber
                .dispose()
                .await
                .unwrap()
                .cleanup_failures
                .is_empty()
        );
        assert!(
            self.native_fiber
                .dispose()
                .await
                .unwrap()
                .cleanup_failures
                .is_empty()
        );
        assert!(
            self.native
                .shutdown(Duration::from_secs(3))
                .await
                .unwrap()
                .all_released
        );
        assert_eq!(self.native.snapshot().occupied, 0);
    }
}
/// A controlled actual process for lifecycle/fault seams, never search-result
/// acceptance. The normal component cases execute the installed real rg.
pub struct SlowEngine {
    pub program: PathBuf,
    _directory: tempfile::TempDir,
}

pub fn slow_engine() -> SlowEngine {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("grep_slow_engine.rs");
    std::fs::write(&source, include_str!("../fixtures/grep_slow_engine.rs.txt")).unwrap();
    let program = directory
        .path()
        .join(format!("slow-engine{}", std::env::consts::EXE_SUFFIX));
    assert!(
        std::process::Command::new("rustc")
            .args(["--crate-name", "grep_slow_engine"])
            .arg(&source)
            .arg("-o")
            .arg(&program)
            .status()
            .unwrap()
            .success()
    );
    SlowEngine {
        program,
        _directory: directory,
    }
}
