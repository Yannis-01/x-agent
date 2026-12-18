#![allow(dead_code)]
use codeagent_plugin_observability_service::{OperationRecordLimits, OperationRecordsHost};
use codeagent_plugin_tool_runtime::{
    ToolRuntimeHost, ToolRuntimeLimits, ToolRuntimeProviderPlugin,
};
use cordis_plugin_sdk::*;
use core_contracts::{CallContext, CancellationToken};
use fs_contracts::*;
use observability_service_contracts::OperationRecorder;
use std::{
    collections::BTreeMap,
    num::NonZeroUsize,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tool_execution_contracts::*;

fn limits() -> ToolRuntimeLimits {
    let n = |v| NonZeroUsize::new(v).unwrap();
    ToolRuntimeLimits {
        max_json_depth: n(32),
        cancellation_poll: Duration::from_millis(2),
        progress_interval: Duration::from_millis(20),
        governance_timeout: Some(Duration::from_secs(2)),
    }
}

fn recorder() -> OperationRecorder {
    let n = |v| NonZeroUsize::new(v).unwrap();
    OperationRecordsHost::new(OperationRecordLimits {
        max_operations: n(256),
        max_active: n(128),
        max_marks: n(32),
        max_query: n(256),
        max_storage_bytes: n(4 * 1024 * 1024),
    })
    .unwrap()
    .recorder()
}

/// In-memory canonical FS. No disk I/O.
#[derive(Default)]
pub struct MemoryFs {
    files: Mutex<BTreeMap<PathBuf, (String, FsVersion)>>,
    next_version: AtomicUsize,
}
impl MemoryFs {
    pub fn text(&self, path: &Path) -> String {
        self.files
            .lock()
            .unwrap()
            .get(path)
            .map(|(text, _)| text.clone())
            .unwrap_or_default()
    }
    pub fn insert(&self, path: impl Into<PathBuf>, text: &str) {
        let version = FsVersion::new(self.next_version.fetch_add(1, Ordering::SeqCst).to_string());
        self.files
            .lock()
            .unwrap()
            .insert(path.into(), (text.to_owned(), version));
    }
}
impl FileStore for MemoryFs {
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
        panic!("unexpected lstat call in MemoryFs fixture")
    }
    fn list_dir<'a>(
        &'a self,
        _target: &'a FsTarget,
        _signal: &'a CancellationToken,
    ) -> FsFuture<'a, Vec<FsDirEntry>> {
        panic!("unexpected list_dir call in MemoryFs fixture")
    }
    fn stream_text<'a>(
        &'a self,
        _target: &'a FsTarget,
        _signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsTextStream> {
        panic!("unexpected stream_text call in MemoryFs fixture")
    }
    fn read_byte_range<'a>(
        &'a self,
        target: &'a FsTarget,
        offset: u64,
        length: u64,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, Vec<u8>> {
        Box::pin(async move {
            if signal.is_cancelled() {
                return Err(FsError::new(FsErrorCode::Aborted, "cancelled"));
            }
            let files = self.files.lock().unwrap();
            let Some((text, _)) = files.get(target.key().as_path()) else {
                return Err(FsError::new(FsErrorCode::NotFound, "missing"));
            };
            let bytes = text.as_bytes();
            let start = offset.min(bytes.len() as u64) as usize;
            let end = (start + length as usize).min(bytes.len());
            Ok(bytes[start..end].to_vec())
        })
    }
    fn edit_text<'a>(
        &'a self,
        _target: &'a FsTarget,
        _edit: &'a FsEditRequest,
        _guard: FsMutationGuard,
        _signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsEditOutcome> {
        panic!("unexpected edit_text call in MemoryFs fixture")
    }
    fn patch_text<'a>(
        &'a self,
        _target: &'a FsTarget,
        _hunks: &'a [FsPatchHunk],
        _guard: FsMutationGuard,
        _signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsEditOutcome> {
        panic!("unexpected patch_text call in MemoryFs fixture")
    }
    fn delete_file<'a>(
        &'a self,
        _target: &'a FsTarget,
        _guard: FsMutationGuard,
        _signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsDeleteOutcome> {
        panic!("unexpected delete_file call in MemoryFs fixture")
    }
    fn move_file<'a>(
        &'a self,
        _src: &'a FsTarget,
        _dst: &'a FsTarget,
        _options: &'a FsMoveOptions,
        _signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsMoveOutcome> {
        panic!("unexpected move_file call in MemoryFs fixture")
    }
    fn watch<'a>(
        &'a self,
        _target: &'a FsTarget,
        _changed: FsWatchCallback,
        _signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsWatchHandle> {
        panic!("unexpected watch call in MemoryFs fixture")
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
            let key = path.to_path_buf();
            Ok(FsTarget::new(FsTargetKey::new(key.clone()), key))
        })
    }
    fn stat<'a>(
        &'a self,
        target: &'a FsTarget,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, Option<FsStat>> {
        Box::pin(async move {
            if signal.is_cancelled() {
                return Err(FsError::new(FsErrorCode::Aborted, "cancelled"));
            }
            let files = self.files.lock().unwrap();
            Ok(files
                .get(target.key().as_path())
                .map(|(text, version)| FsStat {
                    version: version.clone(),
                    kind: FsEntryType::File,
                    size: text.len() as u64,
                    modified: None,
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
            let files = self.files.lock().unwrap();
            let Some((text, version)) = files.get(target.key().as_path()) else {
                return Err(FsError::new(FsErrorCode::NotFound, "missing"));
            };
            Ok(FsTextRead {
                text: text.clone(),
                version: version.clone(),
            })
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
            let files = self.files.lock().unwrap();
            let Some((text, _)) = files.get(target.key().as_path()) else {
                return Err(FsError::new(FsErrorCode::NotFound, "missing"));
            };
            if text.len() as u64 > max_bytes {
                return Err(FsError::new(FsErrorCode::TooLarge, "limit"));
            }
            Ok(text.as_bytes().to_vec())
        })
    }
    fn write_text<'a>(
        &'a self,
        target: &'a FsTarget,
        content: &'a str,
        intent: FsWriteIntent,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsWriteOutcome> {
        Box::pin(async move {
            if signal.is_cancelled() {
                return Err(FsError::new(FsErrorCode::Aborted, "cancelled"));
            }
            if content.contains('\0') {
                return Err(FsError::new(FsErrorCode::NotText, "invalid text"));
            }
            let mut files = self.files.lock().unwrap();
            let key = target.key().as_path().to_path_buf();
            let existing = files.get(&key).map(|(_, version)| version.clone());
            match (&intent, existing.clone()) {
                (FsWriteIntent::CreateIfAbsent, Some(_)) => {
                    return Err(FsError::new(FsErrorCode::AlreadyExists, "exists"));
                }
                (FsWriteIntent::ReplaceIfVersion { version }, Some(current))
                    if *version != current =>
                {
                    return Err(FsError::new(FsErrorCode::StaleVersion, "stale"));
                }
                (FsWriteIntent::ReplaceIfVersion { .. }, None) => {
                    return Err(FsError::new(FsErrorCode::StaleVersion, "missing"));
                }
                _ => {}
            }
            let next = FsVersion::new(self.next_version.fetch_add(1, Ordering::SeqCst).to_string());
            let operation = if existing.is_some() {
                FsWriteOperation::Update
            } else {
                FsWriteOperation::Create
            };
            let before = files
                .insert(key, (content.to_owned(), next.clone()))
                .map(|(old, _)| old.replace("\r\n", "\n"));
            Ok(FsWriteOutcome {
                operation,
                version: Some(next),
                before,
                after: content.replace("\r\n", "\n"),
            })
        })
    }
}

pub struct Fixture {
    pub runtime: Runtime,
    pub context: Context,
    pub authority: Arc<ToolAuthority>,
    pub service: Arc<ToolRuntimeService>,
    pub fs: Arc<MemoryFs>,
    pub main: PathBuf,
    runtime_owner: FiberHandle,
    fs_owner: FiberHandle,
}
impl Fixture {
    pub async fn new() -> Self {
        let authority = Arc::new(ToolAuthority::new());
        let host = Arc::new(
            ToolRuntimeHost::new(
                Arc::clone(&authority),
                limits(),
                tokio::runtime::Handle::current(),
                recorder(),
            )
            .unwrap(),
        );
        let runtime = Runtime::new(tokio::runtime::Handle::current());
        let context = runtime.context();
        let runtime_owner = context
            .spawn(PreparedPlugin::prepare(ToolRuntimeProviderPlugin, host).unwrap())
            .await
            .unwrap();
        let service = lookup::<ToolRuntimeService>(&context).unwrap();
        let fs = Arc::new(MemoryFs::default());
        let provided = fs.clone();
        let fs_owner = context
            .plugin(ProvideFs(std::marker::PhantomData), move || {
                Arc::new(FileSystemService::from_shared(provided.clone()))
            })
            .await
            .unwrap();
        Self {
            runtime,
            context,
            authority,
            service,
            fs,
            main: PathBuf::from(if cfg!(windows) { "C:\\work" } else { "/work" }),
            runtime_owner,
            fs_owner,
        }
    }
    pub async fn close(self) {
        self.fs_owner.dispose().await.unwrap();
        self.runtime_owner.dispose().await.unwrap();
    }
    pub fn policy(&self) -> ToolAccessPolicy {
        ToolAccessPolicy::new(
            self.authority
                .caller("caller".into(), "session".into(), vec![])
                .unwrap(),
            self.authority.root_scope(),
            None,
            Default::default(),
        )
        .unwrap()
    }
    pub fn call_context(&self) -> ToolCallContext {
        let mut request = CallContext::new(
            "request".into(),
            "trace".into(),
            Instant::now() + Duration::from_secs(5),
            "subject".into(),
        );
        request.session_id = Some("session".into());
        ToolCallContext::new(request, self.policy()).unwrap()
    }
    pub fn registration(&self) -> ToolRegistrationOptions {
        ToolRegistrationOptions::new(
            ToolRegistrationOwner::new(),
            ToolSourceId::new("test/notebook").unwrap(),
        )
    }
    pub async fn invoke(&self, call: ToolCall) -> Arc<ToolInvocationResult> {
        match self
            .service
            .prepare(call, self.call_context())
            .await
            .unwrap()
        {
            ToolPreparation::Ready(prepared) => self.service.invoke(prepared).await.unwrap(),
            ToolPreparation::Finished(result) => result,
        }
    }
}

pub fn lookup<S: Service>(context: &Context) -> Option<Arc<S>> {
    let service = context.get::<S>().ok()?;
    Some(Arc::clone(service.trace(context.clone()).original()))
}
pub fn call(name: &str, arguments: serde_json::Value) -> ToolCall {
    ToolCall {
        call_id: "call".into(),
        name: ToolName::new(name).unwrap(),
        arguments,
    }
}
pub fn result(invocation: &Arc<ToolInvocationResult>) -> &ToolResult {
    match invocation.outcome() {
        Ok(ToolOutcome::Completed(result)) => result,
        other => panic!("expected Completed, got {other:?}"),
    }
}

struct ProvideFs<F>(std::marker::PhantomData<F>);
impl<F: Fn() -> Arc<FileSystemService> + Clone + Send + Sync + 'static> Plugin for ProvideFs<F> {
    type Config = F;
    type Input = F;
    type PrepareError = std::convert::Infallible;
    type ApplyError = ResourceError;
    fn name(&self) -> &str {
        "test.fs-provider"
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
        context.provide(input())?;
        Ok(())
    }
}
