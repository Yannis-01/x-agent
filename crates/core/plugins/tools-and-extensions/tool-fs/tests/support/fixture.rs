#![allow(dead_code)]
use codeagent_plugin_observability_service::{OperationRecordLimits, OperationRecordsHost};
use codeagent_plugin_tool_fs::{
    KIA_FILE_DENY_MESSAGE, KiaFileDecision, KiaFileInterceptor, KiaFileMatch, KiaFileVerdict,
    KiaFilesRequest,
};
use codeagent_plugin_tool_runtime::{
    ToolInputRewriterConfig, ToolInputRewriterPlugin, ToolRuntimeHost, ToolRuntimeLimits,
    ToolRuntimeProviderPlugin,
};
use cordis_plugin_sdk::*;
use core_contracts::{CallContext, CancellationToken};
use fs_contracts::{
    FileStore, FileSystemService, FsEntryType, FsError, FsErrorCode, FsStat, FsTarget, FsTargetKey,
    FsTextRead, FsVersion, FsWriteIntent, FsWriteOperation, FsWriteOutcome,
};
use observability_service_contracts::OperationRecorder;
use std::{
    collections::{BTreeMap, BTreeSet},
    num::NonZeroUsize,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tool_execution_contracts::*;

pub fn limits() -> ToolRuntimeLimits {
    let n = |v| NonZeroUsize::new(v).unwrap();
    ToolRuntimeLimits {
        max_active: n(4),
        max_notification_tasks: n(4),
        max_registrations: n(64),
        max_before_policies: n(32),
        max_guards: n(32),
        max_ask_handlers: n(32),
        max_execution_extensions: n(32),
        max_execution_tasks: n(64),
        max_input_rewriters: n(32),
        max_after_policies: n(32),
        max_after_value_bytes: n(4194304),
        max_context_entries: n(16),
        max_context_bytes: n(4096),
        governance_timeout: Duration::from_secs(2),
        max_progress_channels: n(8),
        max_progress_channel_bytes: n(64),
        max_progress_delta_bytes: n(1024),
        max_progress_tail_bytes: n(4096),
        max_progress_tail_entries: n(8),
        progress_interval: Duration::from_millis(20),
        max_error_bytes: n(128),
        max_schema_bytes: n(4096),
        max_schema_cache_entries: n(32),
        max_schema_cache_bytes: n(262_144),
        max_input_bytes: n(65536),
        max_json_depth: n(32),
        cancellation_poll: Duration::from_millis(2),
        retirement_timeout: Duration::from_millis(100),
        notification_timeout: Duration::from_millis(30),
    }
}

pub fn recorder() -> OperationRecorder {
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

/// In-memory canonical FS with a controllable text limit. No disk I/O.
#[derive(Default)]
pub struct MemoryFs {
    files: Mutex<BTreeMap<PathBuf, (String, FsVersion)>>,
    next_version: AtomicUsize,
    pub max_text_bytes: usize,
    pub resolves: AtomicUsize,
    pub reads: AtomicUsize,
    pub writes: AtomicUsize,
    pub fail_read_with: Mutex<Option<FsErrorCode>>,
    /// Test hook: mutate the stored version right before a ReplaceIfVersion
    /// compare, simulating an external write inside the read-to-publish window.
    pub bump_before_replace: Mutex<bool>,
}
impl MemoryFs {
    pub fn new() -> Self {
        Self {
            max_text_bytes: 16 * 1024 * 1024,
            ..Self::default()
        }
    }
    pub fn text(&self, path: &Path) -> String {
        self.files
            .lock()
            .unwrap()
            .get(path)
            .map(|(text, _)| text.clone())
            .unwrap_or_default()
    }
    pub fn bump_before_replace(&self) {
        *self.bump_before_replace.lock().unwrap() = true;
    }
    pub fn insert(&self, path: impl Into<PathBuf>, text: &str) {
        let version = FsVersion::new(self.next_version.fetch_add(1, Ordering::SeqCst).to_string());
        self.files
            .lock()
            .unwrap()
            .insert(path.into(), (text.to_owned(), version));
    }
    fn key(&self, path: &Path) -> PathBuf {
        path.to_path_buf()
    }
}
impl FileStore for MemoryFs {
    fn resolve<'a>(
        &'a self,
        path: &'a Path,
        _cwd: Option<&'a Path>,
        signal: &'a CancellationToken,
    ) -> fs_contracts::FsFuture<'a, FsTarget> {
        self.resolves.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            if signal.is_cancelled() {
                return Err(FsError::new(FsErrorCode::Aborted, "cancelled"));
            }
            let key = self.key(path);
            Ok(FsTarget::new(FsTargetKey::new(key.clone()), key))
        })
    }
    fn stat<'a>(
        &'a self,
        target: &'a FsTarget,
        signal: &'a CancellationToken,
    ) -> fs_contracts::FsFuture<'a, Option<FsStat>> {
        Box::pin(async move {
            if signal.is_cancelled() {
                return Err(FsError::new(FsErrorCode::Aborted, "cancelled"));
            }
            Ok(self
                .files
                .lock()
                .unwrap()
                .get(target.key().as_path())
                .map(|(_, version)| FsStat {
                    version: version.clone(),
                    kind: FsEntryType::File,
                    size: 0,
                    modified: None,
                }))
        })
    }
    fn read_text<'a>(
        &'a self,
        target: &'a FsTarget,
        signal: &'a CancellationToken,
    ) -> fs_contracts::FsFuture<'a, FsTextRead> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            if let Some(code) = *self.fail_read_with.lock().unwrap() {
                return Err(FsError::new(code, "injected"));
            }
            if signal.is_cancelled() {
                return Err(FsError::new(FsErrorCode::Aborted, "cancelled"));
            }
            let files = self.files.lock().unwrap();
            let Some((text, version)) = files.get(target.key().as_path()) else {
                return Err(FsError::new(FsErrorCode::NotFound, "missing"));
            };
            if text.len() > self.max_text_bytes {
                return Err(FsError::new(FsErrorCode::TooLarge, "limit"));
            }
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
    ) -> fs_contracts::FsFuture<'a, Vec<u8>> {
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
    ) -> fs_contracts::FsFuture<'a, FsWriteOutcome> {
        self.writes.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            if signal.is_cancelled() {
                return Err(FsError::new(FsErrorCode::Aborted, "cancelled"));
            }
            let mut files = self.files.lock().unwrap();
            let key = self.key(target.key().as_path());
            if *self.bump_before_replace.lock().unwrap() {
                *self.bump_before_replace.lock().unwrap() = false;
                if let Some((_, version)) = files.get_mut(&key) {
                    *version = FsVersion::new(
                        self.next_version.fetch_add(1, Ordering::SeqCst).to_string(),
                    );
                }
            }
            let existing = files.get(&key).map(|(_, v)| v.clone());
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
                    return Err(FsError::new(FsErrorCode::NotFound, "missing"));
                }
                _ => {}
            }
            let next = FsVersion::new(self.next_version.fetch_add(1, Ordering::SeqCst).to_string());
            let operation = if existing.is_some() {
                FsWriteOperation::Update
            } else {
                FsWriteOperation::Create
            };
            files.insert(key, (content.to_owned(), next.clone()));
            Ok(FsWriteOutcome {
                operation,
                version: Some(next),
            })
        })
    }
}

/// Configurable KIA port: denies exactly the listed paths.
pub struct Kia {
    pub denied: Mutex<Vec<PathBuf>>,
    pub calls: AtomicUsize,
}
impl Kia {
    pub fn new() -> Self {
        Self {
            denied: Mutex::new(Vec::new()),
            calls: AtomicUsize::new(0),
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
    fn intercept_files(
        &self,
        request: KiaFilesRequest,
    ) -> codeagent_plugin_tool_fs::KiaFilesFuture<'_> {
        self.calls.fetch_add(1, Ordering::SeqCst);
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

pub struct Fixture {
    pub runtime: Runtime,
    pub context: Context,
    pub authority: ToolAuthority,
    pub host: Arc<ToolRuntimeHost>,
    pub runtime_owner: FiberHandle,
    pub service: Arc<ToolRuntimeService>,
    pub fs: Arc<MemoryFs>,
    pub fs_owner: FiberHandle,
    pub kia: Arc<Kia>,
    pub main: PathBuf,
    pub rewriters: Mutex<Vec<FiberHandle>>,
}
impl Fixture {
    pub async fn new() -> Self {
        let authority = ToolAuthority::new();
        let host = Arc::new(
            ToolRuntimeHost::new(
                authority.verifier(),
                limits(),
                tokio::runtime::Handle::current(),
                recorder(),
            )
            .unwrap(),
        );
        let runtime = Runtime::new(tokio::runtime::Handle::current());
        let context = runtime.context();
        let runtime_owner = context
            .spawn(PreparedPlugin::prepare(ToolRuntimeProviderPlugin, host.clone()).unwrap())
            .await
            .unwrap();
        let service = lookup::<ToolRuntimeService>(&context).unwrap();
        let fs = Arc::new(MemoryFs::new());
        let provided = fs.clone();
        let fs_owner = context
            .plugin(ProvideFs(std::marker::PhantomData), move || {
                Arc::new(FileSystemService::new(ProvidedStore(provided.clone())))
            })
            .await
            .unwrap();
        Self {
            runtime,
            context,
            authority,
            host,
            runtime_owner,
            service,
            fs,
            fs_owner,
            kia: Arc::new(Kia::new()),
            main: PathBuf::from(if cfg!(windows) { "C:\\work" } else { "/work" }),
            rewriters: Mutex::new(Vec::new()),
        }
    }
    pub fn policy(&self) -> ToolAccessPolicy {
        ToolAccessPolicy::new(
            self.authority
                .caller("caller".into(), "session".into(), vec![])
                .unwrap(),
            self.authority.root_scope(),
            None,
            BTreeSet::new(),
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
            ToolSourceId::new("test/fs").unwrap(),
        )
    }
    /// Install one rewriter producer and return its exact registration receipt.
    pub async fn install_rewriter(
        &self,
        rewriter: ToolInputRewriter,
    ) -> ToolInputRewriteRegistration {
        let output = Arc::new(Mutex::new(None));
        let owner = self
            .context
            .plugin(
                CaptureRewriter,
                (self.authority.root_scope(), rewriter, output.clone()),
            )
            .await
            .unwrap();
        self.rewriters.lock().unwrap().push(owner);
        output.lock().unwrap().take().unwrap()
    }
    /// Install one before policy and return its exact registration. The
    /// factory receives the installing generation's cancellation token.
    pub async fn install_before(
        &self,
        id: ToolPolicyId,
        evaluator: impl Fn(GenerationCancellation) -> ToolBeforeEvaluator
        + Clone
        + Send
        + Sync
        + 'static,
    ) -> ToolBeforeRegistration {
        let output = Arc::new(Mutex::new(None));
        let owner = self
            .context
            .plugin(
                CaptureBefore,
                (
                    self.authority.root_scope(),
                    id,
                    Arc::new(evaluator),
                    output.clone(),
                ),
            )
            .await
            .unwrap();
        self.rewriters.lock().unwrap().push(owner);
        output.lock().unwrap().take().unwrap()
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
    pub async fn close(self) {
        let rewriters = std::mem::take(&mut *self.rewriters.lock().unwrap());
        for owner in rewriters {
            assert!(owner.dispose().await.unwrap().cleanup_failures.is_empty());
        }
        assert!(
            self.fs_owner
                .dispose()
                .await
                .unwrap()
                .cleanup_failures
                .is_empty()
        );
        assert!(
            self.runtime_owner
                .dispose()
                .await
                .unwrap()
                .cleanup_failures
                .is_empty()
        );
    }
}

pub fn lookup<S: Service>(context: &Context) -> Option<Arc<S>> {
    let service = context.get::<S>().ok()?;
    Some(Arc::clone(service.trace(context.clone()).original()))
}
pub fn options() -> ToolRegistrationOptions {
    ToolRegistrationOptions::new(
        ToolRegistrationOwner::new(),
        ToolSourceId::new("test/fs").unwrap(),
    )
}
pub fn call(name: &str, arguments: serde_json::Value) -> ToolCall {
    ToolCall {
        call_id: "call".into(),
        name: ToolName::new(name).unwrap(),
        arguments,
    }
}
pub fn result(invocation: &ToolInvocationResult) -> &ToolResult {
    match invocation.outcome() {
        Ok(ToolOutcome::Completed(result)) => result,
        other => panic!("expected Completed, got {other:?}"),
    }
}
pub fn denied_by_kia(invocation: &ToolInvocationResult) -> bool {
    matches!(invocation.outcome(), Ok(ToolOutcome::Denied { reason, .. }) if KIA_FILE_DENY_MESSAGE.starts_with(reason.as_str()))
}

struct ProvidedStore(Arc<MemoryFs>);
impl FileStore for ProvidedStore {
    fn resolve<'a>(
        &'a self,
        path: &'a Path,
        cwd: Option<&'a Path>,
        signal: &'a CancellationToken,
    ) -> fs_contracts::FsFuture<'a, FsTarget> {
        self.0.resolve(path, cwd, signal)
    }
    fn stat<'a>(
        &'a self,
        target: &'a FsTarget,
        signal: &'a CancellationToken,
    ) -> fs_contracts::FsFuture<'a, Option<FsStat>> {
        self.0.stat(target, signal)
    }
    fn read_text<'a>(
        &'a self,
        target: &'a FsTarget,
        signal: &'a CancellationToken,
    ) -> fs_contracts::FsFuture<'a, FsTextRead> {
        self.0.read_text(target, signal)
    }
    fn read_bytes<'a>(
        &'a self,
        target: &'a FsTarget,
        max: u64,
        signal: &'a CancellationToken,
    ) -> fs_contracts::FsFuture<'a, Vec<u8>> {
        self.0.read_bytes(target, max, signal)
    }
    fn write_text<'a>(
        &'a self,
        target: &'a FsTarget,
        content: &'a str,
        intent: FsWriteIntent,
        signal: &'a CancellationToken,
    ) -> fs_contracts::FsFuture<'a, FsWriteOutcome> {
        self.0.write_text(target, content, intent, signal)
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

struct CaptureRewriter;
impl Plugin for CaptureRewriter {
    type Config = (
        ScopeKey,
        ToolInputRewriter,
        Arc<Mutex<Option<ToolInputRewriteRegistration>>>,
    );
    type Input = Self::Config;
    type PrepareError = std::convert::Infallible;
    type ApplyError = codeagent_plugin_tool_runtime::ToolRuntimeProviderError;
    fn name(&self) -> &str {
        "test.fs-capture-rewriter"
    }
    fn prepare(&self, input: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(input)
    }
    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none().require::<ToolRuntimeService>()
    }
    async fn apply(
        &self,
        context: PluginRunContext,
        input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let receipt = ToolInputRewriterPlugin::install_owned(
            context,
            &ToolInputRewriterConfig {
                scope: input.0.clone(),
                priority: 0,
                rewriter: input.1.clone(),
            },
        )
        .await?;
        *input.2.lock().unwrap() = Some(receipt);
        Ok(())
    }
}

struct CaptureBefore;
impl Plugin for CaptureBefore {
    type Config = (
        ScopeKey,
        ToolPolicyId,
        Arc<dyn Fn(GenerationCancellation) -> ToolBeforeEvaluator + Send + Sync>,
        Arc<Mutex<Option<ToolBeforeRegistration>>>,
    );
    type Input = Self::Config;
    type PrepareError = std::convert::Infallible;
    type ApplyError = codeagent_plugin_tool_runtime::ToolRuntimeProviderError;
    fn name(&self) -> &str {
        "test.fs-capture-before"
    }
    fn prepare(&self, input: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(input)
    }
    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none().require::<ToolRuntimeService>()
    }
    async fn apply(
        &self,
        context: PluginRunContext,
        input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let owner = context.cancellation();
        let receipt = codeagent_plugin_tool_runtime::ToolBeforePolicyPlugin::install_owned(
            context,
            &codeagent_plugin_tool_runtime::ToolBeforePolicyConfig {
                id: input.1.clone(),
                scope: input.0.clone(),
                priority: 0,
                middleware: vec![],
                evaluator: input.2(owner),
            },
        )
        .await?;
        *input.3.lock().unwrap() = Some(receipt);
        Ok(())
    }
}
/// Minimal raw-text body for shadow definitions that must not touch the FS.
pub fn raw_text(text: impl Into<String>) -> ToolBodyOutput {
    ToolBodyOutput::Produced(ToolRawOutput::new(serde_json::Value::String(text.into())))
}
pub fn text_descriptor() -> ToolOutputDescriptor {
    Arc::new(|raw| {
        raw.value()
            .as_str()
            .map(ToolResult::text)
            .ok_or_else(|| ToolRuntimeError::Execution {
                detail: "fixture expected raw text".into(),
            })
    })
}
