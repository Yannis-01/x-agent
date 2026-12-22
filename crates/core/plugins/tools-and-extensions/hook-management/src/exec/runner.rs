use crate::{
    codec,
    config::{Entry, ScopedStore, snapshot as registry},
    merge,
    plugin::hook_context::HookContextQueue,
};
use configuration_and_feature_flags_contracts::{
    services::{
        BoundWorkspace,
        settings_events::{ChangeTarget, SettingsChange},
    },
    settings::{ConfigSource, LayerHash, WorkspaceBinding},
};
use context_management_contracts::SessionId;
use context_management_contracts::session::service::SessionMetaService;
use cordis_plugin_sdk::{DispatchMode, EventRouting, GenerationCancellation, ServiceRef};
use core_runtime_services::server_lifecycle::{ReloadRequested, ReloadScope, ReloadType};
use futures_util::{FutureExt, StreamExt, stream::FuturesUnordered};
use hook_management_contracts::*;
use permission_contracts::QuerySessionPermissionMode as _;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::{Semaphore, watch},
    time::{Instant, timeout_at},
};
use tracing::Instrument;

type OnceGates = HashMap<(String, String), Arc<tokio::sync::Mutex<()>>>;
struct SettingsWorkspace {
    bound: BoundWorkspace,
    // Settings events carry a canonical project root. Keep the caller's spelling as the
    // snapshot key, even when it differs (e.g. a Windows path without the verbatim prefix).
    canonical_cwd: std::path::PathBuf,
    published_sources: Vec<(ConfigSource, LayerHash)>,
}
type SettingsWorkspaces = HashMap<std::path::PathBuf, SettingsWorkspace>;

#[derive(Clone)]
struct PluginRecord {
    plugin_id: String,
    version: String,
    scope: PluginHookScope,
    hook_count: usize,
    generation: u64,
    content_hash: String,
    token: u64,
    owner_lease: String,
    epoch: u64,
}

/// Hook 请求停止时暂存的原因；等 Agent Runtime 的下一个 phase/lifecycle
/// waterfall 消费，避免直接用用户 abort 语义打断当前 Run。
#[derive(Clone)]
pub(crate) struct PendingStop {
    pub reason: String,
}

#[derive(Default)]
pub(crate) struct PendingStops(Mutex<HashMap<String, PendingStop>>);

impl PendingStops {
    pub(crate) fn record(&self, session: &str, batch: &HookBatchResult) {
        if !batch.stop_loop {
            return;
        }
        let reason = batch
            .results
            .iter()
            .find_map(|result| result.stop_reason.clone())
            .or_else(|| {
                batch
                    .results
                    .iter()
                    .find_map(|result| result.reason.clone())
            })
            .unwrap_or_else(|| "Hook requested stop.".into());
        self.0
            .lock()
            .unwrap()
            .insert(session.to_owned(), PendingStop { reason });
    }

    pub(crate) fn take(&self, session: &str) -> Option<PendingStop> {
        self.0.lock().unwrap().remove(session)
    }

    pub(crate) fn clear(&self, session: &str) {
        self.0.lock().unwrap().remove(session);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SettingsLoad {
    IfMissing,
    Review,
    Refresh,
}

/// One `KEY=VALUE` line of an environment script, as a name and a value.
///
/// Only the two plain forms a hook is documented to write are recognised:
/// `export KEY=VALUE` and `KEY=VALUE`. Anything else, including quotes,
/// references to other variables and command substitutions, is left to the
/// hook that wrote it: the line is ignored and nothing is evaluated. A name
/// must look like a portable shell identifier, and a value must not contain
/// a NUL, which no child process could receive.
fn parse_environment_line(line: &str) -> Option<(String, String)> {
    let line = line.trim();
    let assignment = line.strip_prefix("export ").map(str::trim_start);
    let (name, value) = assignment.unwrap_or(line).split_once('=')?;
    if is_environment_name(name)
        && !value.contains(['\0', '$', '`'])
        && !value.starts_with(['\'', '"'])
    {
        Some((name.to_owned(), value.to_owned()))
    } else {
        None
    }
}

fn is_environment_name(name: &str) -> bool {
    !name.is_empty()
        && !name.as_bytes()[0].is_ascii_digit()
        && name
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '_')
}

/// The hook settings view is bound to the directory itself; project scope comes from the settings
/// sources the provider resolves above it.
fn workspace_binding(cwd: &std::path::Path) -> WorkspaceBinding {
    WorkspaceBinding {
        root: cwd.to_owned(),
        directory: cwd.to_owned(),
        enabled_sources: None,
        flag_document: None,
    }
}
const CONTEXT_INLINE_LIMIT_CHARS: usize = 10000;
const CONTEXT_PREVIEW_CHARS: usize = 2000;
const SESSION_END_BUDGET_MS: u64 = 1500;
/// A generation-owned executor. Only the trusted composition root supplies HookHost.
pub struct HooksEngine {
    host: Arc<dyn HookHost>,
    settings: Option<Arc<configuration_and_feature_flags_contracts::services::SettingsProvider>>,
    session_meta: Option<ServiceRef<SessionMetaService>>,
    transcript:
        Option<ServiceRef<context_management_contracts::transcript::service::TranscriptService>>,
    settings_workspaces: tokio::sync::Mutex<SettingsWorkspaces>,
    reports: Arc<dyn HookReportSink>,
    cancellation: GenerationCancellation,
    store: ScopedStore,
    once: Mutex<HashSet<(String, String)>>,
    once_running: Mutex<OnceGates>,
    inflight: crate::exec::quota::FairQuota,
    commands: Arc<Semaphore>,
    disabled: AtomicBool,
    sessions: Mutex<HashMap<String, watch::Sender<bool>>>,
    stop_continue: Mutex<HashMap<String, usize>>,
    pub(crate) pending_stops: PendingStops,
    pub(crate) hook_contexts: Arc<HookContextQueue>,
    artifacts: Mutex<HashMap<String, Arc<crate::lifecycle::context::ContextDirectory>>>,
    environments: Mutex<HashMap<String, Arc<tempfile::TempDir>>>,
    environment_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    environment_scripts: Mutex<HashMap<String, std::collections::BTreeMap<u8, String>>>,
    env_deltas: Mutex<HashMap<String, BTreeMap<String, String>>>,
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    defaults: crate::exec::defaults::ExecutionDefaults,
    invocation_counter: AtomicU64,
    pub(crate) notifications: Arc<crate::lifecycle::notifications::Notifications>,
    permission_mode: Option<ServiceRef<permission_contracts::SessionPermissionModeQueryService>>,
    plugin_entries: Mutex<Vec<Entry>>,
    plugin_index: Mutex<HashMap<String, PluginRecord>>,
    lease_epochs: Mutex<HashMap<String, u64>>,
    retired_leases: Mutex<HashSet<String>>,
    plugin_epoch: AtomicU64,
    plugin_token: AtomicU64,
    plugin_generation: AtomicU64,
    ctx: cordis_plugin_sdk::PluginRunContext,
}
impl HooksEngine {
    pub fn new(
        host: Arc<dyn HookHost>,
        cancellation: GenerationCancellation,
        reports: Option<Arc<dyn HookReportSink>>,
        settings: Option<
            Arc<configuration_and_feature_flags_contracts::services::SettingsProvider>,
        >,
        session_meta: Option<ServiceRef<SessionMetaService>>,
        transcript: Option<
            ServiceRef<context_management_contracts::transcript::service::TranscriptService>,
        >,
        ctx: cordis_plugin_sdk::PluginRunContext,
    ) -> Self {
        Self {
            host,
            settings,
            session_meta,
            transcript,
            ctx,
            settings_workspaces: Default::default(),
            cancellation,
            store: ScopedStore::default(),
            once: Mutex::new(HashSet::new()),
            once_running: Mutex::new(HashMap::new()),
            inflight: crate::exec::quota::process_quota(),
            commands: crate::exec::defaults::command_limiter(),
            disabled: AtomicBool::new(false),
            sessions: Mutex::new(HashMap::new()),
            stop_continue: Mutex::new(HashMap::new()),
            pending_stops: Default::default(),
            hook_contexts: Arc::new(HookContextQueue::default()),
            artifacts: Mutex::new(HashMap::new()),
            environments: Mutex::new(HashMap::new()),
            environment_locks: Mutex::new(HashMap::new()),
            environment_scripts: Mutex::new(HashMap::new()),
            env_deltas: Mutex::new(HashMap::new()),
            tasks: Mutex::new(Vec::new()),
            defaults: crate::exec::defaults::ExecutionDefaults::from_environment(),
            invocation_counter: AtomicU64::new(1),
            notifications: Arc::new(crate::lifecycle::notifications::Notifications::default()),
            permission_mode: None,
            plugin_entries: Mutex::new(Vec::new()),
            plugin_index: Mutex::new(HashMap::new()),
            lease_epochs: Mutex::new(HashMap::new()),
            retired_leases: Mutex::new(HashSet::new()),
            plugin_epoch: AtomicU64::new(1),
            plugin_token: AtomicU64::new(1),
            plugin_generation: AtomicU64::new(1),
            reports: reports.unwrap_or_else(|| Arc::new(TraceReports)),
        }
    }
    /// Inject the permission-mode query service discovered at plugin apply time.
    pub(crate) fn with_permission_mode(
        mut self,
        service: Option<ServiceRef<permission_contracts::SessionPermissionModeQueryService>>,
    ) -> Self {
        self.permission_mode = service;
        self
    }

    /// Fill the shared hook envelope fields the owning event does not provide:
    /// the session's permission mode, the default `main` agent type, and the
    /// transcript path (an empty string when no transcript is available).
    pub(crate) async fn inject_common(&self, input: &mut serde_json::Value, session_id: &str) {
        if let Some(service) = &self.permission_mode {
            let mode = service
                .call_async(|service, _| async move {
                    service
                        .get_session_permission_mode(session_id.to_owned())
                        .await
                })
                .await
                .ok()
                .and_then(Result::ok);
            if let Some(mode) = mode {
                input["permission_mode"] = serde_json::json!(mode);
            }
        }
        if input.get("agent_type").is_none() {
            input["agent_type"] = serde_json::json!("main");
        }
        let transcript = self.transcript_path(session_id).await.unwrap_or_default();
        input["transcript_path"] = serde_json::json!(transcript);
    }
    pub(crate) async fn deliver_notification(
        &self,
        request: &ExecuteCodeAgentHookRequest,
        batch: HookBatchResult,
    ) -> Result<(), HookError> {
        if batch.results.is_empty() {
            return Ok(());
        }
        let mut session = self
            .sessions
            .lock()
            .unwrap()
            .get(&request.session_id)
            .map(watch::Sender::subscribe)
            .ok_or(HookError::Retired)?;
        for result in batch.results {
            if result.stop_loop
                || result.decision == Some(HookDecision::Deny)
                || result.reason.is_some()
                || result.additional_context.is_some()
                || result.system_message.is_some()
                || result.environment_script.is_some()
                || result.env_delta.is_some()
                || result.effects.initial_user_message.is_some()
                || result.effects.session_title.is_some()
                || result.effects.watch_paths.is_some()
                || result.effects.reload_skills.is_some()
                || result.effects.terminal_sequence.is_some()
                || result.effects.elicitation_action.is_some()
                || result.effects.display_content.is_some()
                || result.effects.elicitation_content.is_some()
                || result.effects.elicitation_response.is_some()
            {
                tokio::select! {_=self.cancellation.cancelled()=>return Err(HookError::Retired),_=session.wait_for(|closed|*closed)=>return Err(HookError::Retired),value=self.host.deliver(request,result)=>value?}
            }
        }
        Ok(())
    }
    fn session_status(&self, session_id: &str) -> Result<watch::Receiver<bool>, HookError> {
        let mut sessions = self.sessions.lock().unwrap();
        if sessions.len() >= 4096 && !sessions.contains_key(session_id) {
            return Err(HookError::Overload);
        }
        Ok(sessions
            .entry(session_id.into())
            .or_insert_with(|| watch::channel(false).0)
            .subscribe())
    }
    fn available(&self) -> Result<(), HookError> {
        if self.cancellation.is_cancelled() {
            Err(HookError::Retired)
        } else {
            Ok(())
        }
    }
    pub(crate) async fn shutdown(&self) {
        self.settings_workspaces.lock().await.clear();
        self.store.clear();
        self.stop_continue.lock().unwrap().clear();
        self.hook_contexts.clear_all();
        for (_, sender) in self.sessions.lock().unwrap().drain() {
            let _ = sender.send(true);
        }
        let tasks = std::mem::take(&mut *self.tasks.lock().unwrap());
        for task in &tasks {
            task.abort();
        }
        for task in tasks {
            let _ = task.await;
        }
        self.artifacts.lock().unwrap().clear();
        self.environments.lock().unwrap().clear();
        self.environment_locks.lock().unwrap().clear();
        self.environment_scripts.lock().unwrap().clear();
        self.env_deltas.lock().unwrap().clear();
        self.notifications.clear();
        self.once.lock().unwrap().clear();
        self.once_running.lock().unwrap().clear();
    }

    pub(crate) async fn prepare_settings(
        &self,
        session: Option<&str>,
        cwd: &std::path::Path,
        for_review: bool,
    ) -> Result<(), HookError> {
        if self.settings.is_none()
            || (!for_review && self.store.settings_generation(cwd, session).is_some())
        {
            return Ok(());
        }
        let mode = if for_review {
            SettingsLoad::Review
        } else {
            SettingsLoad::IfMissing
        };
        self.load_settings(session, workspace_binding(cwd), mode)
            .await
            .map(|_| ())
    }

    /// Fill the public cwd pool before the directory is first used.
    pub(crate) async fn prewarm(&self, cwd: &std::path::Path) {
        if self.settings.is_none()
            || self.store.settings_generation(cwd, None).is_some()
            || !crate::config::settings::has_project_settings(cwd)
        {
            return;
        }
        if self.prepare_settings(None, cwd, false).await.is_err() {
            agent_telemetry::event!(Warn, "hook.settings_prewarm_failed");
            tracing::warn!("hook.settings_prewarm_failed");
        }
    }

    /// Prewarm inside the engine's task set, so retirement aborts it with everything else.
    pub(crate) fn spawn_prewarm(self: &Arc<Self>, cwds: Vec<std::path::PathBuf>) {
        if self.settings.is_none() || cwds.is_empty() {
            return;
        }
        let engine = self.clone();
        let handle = tokio::spawn(async move {
            for cwd in cwds {
                if engine.cancellation.is_cancelled() {
                    break;
                }
                engine.prewarm(&cwd).await;
            }
        });
        self.tasks.lock().unwrap().push(handle);
    }

    async fn load_settings(
        &self,
        session: Option<&str>,
        binding: WorkspaceBinding,
        mode: SettingsLoad,
    ) -> Result<u64, HookError> {
        self.available()?;
        let provider = self
            .settings
            .as_ref()
            .ok_or_else(|| HookError::Unavailable("settings provider not connected".into()))?;
        let mut closed = session.map(|id| self.session_status(id)).transpose()?;
        let close_state = closed.clone();
        let load = async {
            let cwd = binding.directory.clone();
            let mut workspaces = self.settings_workspaces.lock().await;
            self.available()?;
            if mode == SettingsLoad::IfMissing
                && let Some(generation) = self.store.settings_generation(&cwd, session)
            {
                return Ok(generation);
            }
            use crate::config::settings::SettingsSnapshot;
            let mut bound = if workspaces.contains_key(&cwd) {
                None
            } else {
                let bound = SettingsSnapshot::bind(provider, binding).await?;
                let directory = cwd.clone();
                let canonical_cwd = tokio::task::spawn_blocking(move || directory.canonicalize())
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .unwrap_or_else(|| cwd.clone());
                Some(SettingsWorkspace {
                    bound,
                    canonical_cwd,
                    published_sources: Vec::new(),
                })
            };
            let workspace = bound.as_mut().or_else(|| workspaces.get_mut(&cwd)).unwrap();
            let candidate = SettingsSnapshot::read(provider, &workspace.bound, &cwd).await?;
            let _sessions = self.sessions.lock().unwrap();
            self.available()?;
            if close_state.as_ref().is_some_and(|closed| *closed.borrow()) {
                return Err(HookError::Retired);
            }
            // A review reads the last accepted policy. Re-publishing an unchanged
            // snapshot would retire outstanding guard rechecks even on a veto.
            if mode == SettingsLoad::Review
                && workspace.published_sources == candidate.sources
                && let Some(generation) = self.store.settings_generation(&cwd, session)
            {
                return Ok(generation);
            }
            let generation = self.store.publish_settings(
                &cwd,
                candidate.entries,
                session.map(|id| (id, candidate.frozen)),
                mode != SettingsLoad::IfMissing,
            )?;
            workspace.published_sources = candidate.sources;
            if let Some(bound) = bound {
                workspaces.insert(cwd, bound);
            }
            Ok(generation)
        };
        tokio::select! {
            biased;
            _ = self.cancellation.cancelled() => Err(HookError::Retired),
            _ = async {
                if let Some(closed) = &mut closed {
                    let _ = closed.wait_for(|closed| *closed).await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => Err(HookError::Retired),
            result = load => result,
        }
    }

    /// Refresh every workspace the change can reach: a project-scoped change reloads the bound
    /// cwds under its root and binds the root itself, a user, additional or flag change reaches all.
    pub(crate) async fn refresh_settings(&self, change: &SettingsChange) {
        if !matches!(
            change.target,
            ChangeTarget::SettingsLayer(
                ConfigSource::User
                    | ConfigSource::Additional
                    | ConfigSource::Project
                    | ConfigSource::Local
                    | ConfigSource::Flag
            )
        ) {
            return;
        }
        if self.settings.is_none() {
            return;
        }
        let mut targets: Vec<std::path::PathBuf> = self
            .settings_workspaces
            .lock()
            .await
            .iter()
            .filter(|(cwd, workspace)| {
                change.project_root.as_ref().is_none_or(|root| {
                    cwd.starts_with(root) || workspace.canonical_cwd.starts_with(root)
                })
            })
            .map(|(cwd, _)| cwd.clone())
            .collect();
        if let Some(root) = change.project_root.as_ref()
            && !targets.iter().any(|cwd| cwd == root)
        {
            targets.push(root.clone());
        }
        for cwd in targets {
            if self.cancellation.is_cancelled() {
                break;
            }
            if self
                .load_settings(None, workspace_binding(&cwd), SettingsLoad::Refresh)
                .await
                .is_err()
            {
                agent_telemetry::event!(Warn, "hook.settings_refresh_failed");
                tracing::warn!("hook.settings_refresh_failed");
            }
        }
    }

    pub(crate) fn session_cwd(&self, session: &str) -> Option<std::path::PathBuf> {
        self.store.session_cwd(session)
    }

    /// Claude sends `stop_hook_active=true` when this continuation was caused by
    /// an earlier Stop hook block. The runner already tracks consecutive blocks.
    pub(crate) fn stop_hook_active(&self, session: &str) -> bool {
        self.stop_continue.lock().unwrap().contains_key(session)
    }

    /// 强制刷新单个会话的设置快照；不检查该会话是否已冻结。
    pub(crate) fn reload_session_settings(&self, session: &str) {
        self.store.reload_session_settings(session);
    }

    /// SessionStart can install skills/commands on disk. Reload through the
    /// owning extension plugins so slash-command synchronization and hook
    /// definitions stay in one place.
    pub(crate) async fn reload_extensions(&self, cwd: &std::path::Path) -> Result<(), HookError> {
        let context = self.ctx.with_event_routing(EventRouting::Broadcast);
        for target in [ReloadType::Skills, ReloadType::Commands] {
            let request = ReloadRequested {
                reload_id: format!("hook-session-start-{target:?}"),
                scope: ReloadScope::All,
                target,
                directory: Some(cwd.to_path_buf()),
                workspace: None,
            };
            let outputs = context
                .events()
                .dispatch::<ReloadRequested>(DispatchMode::Parallel, request)
                .map_err(|error| HookError::Unavailable(error.to_string()))?
                .collect()
                .await
                .map_err(|error| HookError::Unavailable(error.to_string()))?;
            let failed: u64 = outputs.iter().map(|result| result.failed).sum();
            if failed > 0 {
                return Err(HookError::Unavailable("extension reload failed".into()));
            }
        }
        Ok(())
    }

    /// The session environment a tool call contributes to its child processes:
    /// the `env_delta` values hooks returned, over the `KEY=VALUE` lines of the
    /// environment scripts of the session. Nothing here is evaluated.
    /// FileChanged 静态 matcher 路径（matcher 为管道分隔文件名，相对 cwd 解析），
    /// 与 hook 出参动态 watchPaths 合并构成 watch 集合（对齐 3.x resolveWatchPaths）。
    pub(crate) fn file_changed_static_paths(
        &self,
        session: &str,
        cwd: &std::path::Path,
    ) -> Vec<String> {
        let snapshot = self.store.current(cwd, session, false);
        let mut out = Vec::new();
        for entry in &snapshot.entries {
            if entry.event != "FileChanged" {
                continue;
            }
            let Some(matcher) = &entry.matcher else {
                continue;
            };
            for name in matcher.split('|').map(str::trim).filter(|s| !s.is_empty()) {
                let path = std::path::Path::new(name);
                let resolved = if path.is_absolute() {
                    path.to_path_buf()
                } else {
                    cwd.join(path)
                };
                out.push(resolved.to_string_lossy().into_owned());
            }
        }
        out.sort();
        out.dedup();
        out
    }

    fn emit_hook_execution(
        &self,
        session: &str,
        payload: hook_management_contracts::services::HookExecutionPayload,
    ) {
        use cordis_plugin_sdk::Event as _;
        let _ = self
            .ctx
            .emit::<hook_management_contracts::services::HookExecutionEvent>(
                crate::plugin::hook_envelope::envelope(
                    hook_management_contracts::services::HookExecutionEvent::NAME,
                    session,
                    payload,
                ),
            );
    }

    fn emit_hook_output(
        &self,
        session: &str,
        payload: hook_management_contracts::services::HookOutputPayload,
    ) {
        use cordis_plugin_sdk::Event as _;
        let _ = self
            .ctx
            .emit::<hook_management_contracts::services::HookOutputEvent>(
                crate::plugin::hook_envelope::envelope(
                    hook_management_contracts::services::HookOutputEvent::NAME,
                    session,
                    payload,
                ),
            );
    }

    pub(crate) fn session_environment(&self, session: &str) -> BTreeMap<String, String> {
        let mut entries = BTreeMap::new();
        if let Some(phases) = self.environment_scripts.lock().unwrap().get(session) {
            for line in phases.values().flat_map(|phase| phase.lines()) {
                if let Some((name, value)) = parse_environment_line(line) {
                    entries.insert(name, value);
                }
            }
        }
        entries.extend(
            self.env_deltas
                .lock()
                .unwrap()
                .get(session)
                .cloned()
                .unwrap_or_default(),
        );
        entries
    }

    async fn permission_mode(&self, session_id: &str) -> Option<String> {
        // Mirrors the permission plugin's session metadata contract.
        const PLUGIN: &str = "codeagent.permission";
        const NAME: &str = "permission_mode";
        let service = self.session_meta.as_ref()?;
        let session_id = SessionId::from(session_id.to_owned());
        let value = service
            .call_async(move |lease, _| async move {
                lease
                    .call_async(move |service| {
                        let session_id = session_id.clone();
                        async move {
                            service
                                .api
                                .get_session_meta(&session_id, PLUGIN, NAME)
                                .await
                        }
                    })
                    .await
            })
            .await
            .ok()?
            .ok()?;
        value?.as_str().map(str::to_owned)
    }

    /// 会话转录文件的绝对路径；会话没有文件形态转录时返回 `None`。
    pub(crate) fn register_plugin(
        &self,
        mut source: PluginHookSource,
        mut registrations: Vec<HookRegistration>,
    ) -> Result<PluginHookRegistration, HookError> {
        if !source.cwd.is_absolute() {
            return Err(HookError::Invalid(
                "plugin hook cwd must be absolute".into(),
            ));
        }
        let source_id = source.source_id();
        let epoch = {
            let mut epochs = self.lease_epochs.lock().unwrap();
            *epochs
                .entry(source.owner_lease.clone())
                .or_insert_with(|| self.plugin_epoch.fetch_add(1, Ordering::SeqCst))
        };
        if self
            .retired_leases
            .lock()
            .unwrap()
            .contains(&source.owner_lease)
        {
            return Err(HookError::Retired);
        }
        if let Some(record) = self.plugin_index.lock().unwrap().get(&source_id)
            && record.epoch > epoch
        {
            return Err(HookError::Retired);
        }

        let level = match source.scope {
            PluginHookScope::Global => HookLevel::User,
            PluginHookScope::Project { .. } | PluginHookScope::Local { .. } => HookLevel::Project,
        };
        let mut hasher = sha2::Sha256::new();
        use sha2::Digest as _;
        hasher.update(source_id.as_bytes());
        for registration in &mut registrations {
            registration.origin = HookOrigin {
                dialect: HookDialect::CodeAgent,
                id: source_id.clone(),
                level,
                kind: HookSourceKind::Plugin,
                cwd: source.cwd.clone(),
                session_id: None,
                content_hash: String::new(),
                security: false,
            };
            hasher.update(
                serde_json::to_string(&registration.settings)
                    .unwrap_or_default()
                    .as_bytes(),
            );
        }
        let content_hash = hex::encode(hasher.finalize());
        for registration in &mut registrations {
            registration.origin.content_hash = content_hash.clone();
        }
        let entries = registry::build(registrations)?.entries;
        let hook_count = entries.len();
        let generation = self.plugin_generation.fetch_add(1, Ordering::SeqCst);
        let token = self.plugin_token.fetch_add(1, Ordering::SeqCst);
        {
            let mut managed = self.plugin_entries.lock().unwrap();
            managed.retain(|entry| entry.origin.id != source_id);
            managed.extend(entries);
        }
        self.plugin_index.lock().unwrap().insert(
            source_id.clone(),
            PluginRecord {
                plugin_id: source.plugin_id,
                version: source.version,
                scope: source.scope,
                hook_count,
                generation,
                content_hash: content_hash.clone(),
                token,
                owner_lease: source.owner_lease,
                epoch,
            },
        );
        Ok(PluginHookRegistration {
            generation,
            token,
            content_hash,
        })
    }

    pub(crate) fn unregister_plugin(&self, source_id: &str, token: u64) -> Result<bool, HookError> {
        let record = {
            let mut index = self.plugin_index.lock().unwrap();
            match index.get(source_id) {
                Some(record) if record.token == token => index.remove(source_id),
                _ => None,
            }
        };
        let Some(record) = record else {
            return Ok(false);
        };
        self.plugin_entries
            .lock()
            .unwrap()
            .retain(|entry| entry.origin.id != source_id);
        self.plugin_generation.fetch_add(1, Ordering::SeqCst);
        let _ = record;
        Ok(true)
    }

    pub(crate) fn prune_plugin_sources(
        &self,
        owner_lease: &str,
        keep: Vec<String>,
    ) -> Result<usize, HookError> {
        let mut index = self.plugin_index.lock().unwrap();
        let removed: Vec<String> = index
            .iter()
            .filter(|(id, record)| record.owner_lease == owner_lease && !keep.contains(id))
            .map(|(id, _)| id.clone())
            .collect();
        for id in &removed {
            index.remove(id);
        }
        drop(index);
        if !removed.is_empty() {
            self.plugin_entries
                .lock()
                .unwrap()
                .retain(|entry| !removed.contains(&entry.origin.id));
            self.plugin_generation.fetch_add(1, Ordering::SeqCst);
        }
        Ok(removed.len())
    }

    pub(crate) fn retire_plugin_owner(&self, owner_lease: &str) -> Result<usize, HookError> {
        let removed: Vec<String> = {
            let mut index = self.plugin_index.lock().unwrap();
            let removed: Vec<String> = index
                .iter()
                .filter(|(_, record)| record.owner_lease == owner_lease)
                .map(|(id, _)| id.clone())
                .collect();
            for id in &removed {
                index.remove(id);
            }
            removed
        };
        self.retired_leases
            .lock()
            .unwrap()
            .insert(owner_lease.to_owned());
        self.plugin_entries
            .lock()
            .unwrap()
            .retain(|entry| !removed.contains(&entry.origin.id));
        if !removed.is_empty() {
            self.plugin_generation.fetch_add(1, Ordering::SeqCst);
        }
        Ok(removed.len())
    }

    pub(crate) fn plugin_hooks(&self) -> Result<Vec<PluginHookIndexEntry>, HookError> {
        let mut entries: Vec<PluginHookIndexEntry> = self
            .plugin_index
            .lock()
            .unwrap()
            .iter()
            .map(|(id, record)| PluginHookIndexEntry {
                source_id: id.clone(),
                plugin_id: record.plugin_id.clone(),
                version: record.version.clone(),
                scope: record.scope.clone(),
                hook_count: record.hook_count,
                generation: record.generation,
                content_hash: record.content_hash.clone(),
            })
            .collect();
        entries.sort_by(|a, b| a.source_id.cmp(&b.source_id));
        Ok(entries)
    }

    /// Managed plugin entries visible for `cwd`, applying Local > Project >
    /// Global and longest-root priority per plugin id. `include_disabled`
    /// keeps entries for listing; execution always excludes them.
    fn managed_plugin_entries(&self, cwd: &std::path::Path, include_disabled: bool) -> Vec<Entry> {
        let index = self.plugin_index.lock().unwrap();
        let mut winners: HashMap<String, (u8, usize, String)> = HashMap::new();
        let canonical_cwd = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
        for (id, record) in index.iter() {
            let (precedence, root_len, covers) = match &record.scope {
                PluginHookScope::Global => (1, 0, true),
                PluginHookScope::Project { root } | PluginHookScope::Local { root } => {
                    let canonical_root =
                        std::fs::canonicalize(root).unwrap_or_else(|_| root.clone());
                    let precedence = if matches!(record.scope, PluginHookScope::Local { .. }) {
                        3
                    } else {
                        2
                    };
                    (
                        precedence,
                        canonical_root.components().count(),
                        canonical_cwd.starts_with(&canonical_root),
                    )
                }
            };
            if !covers {
                continue;
            }
            let better = match winners.get(&record.plugin_id) {
                Some((best_precedence, best_len, _)) => {
                    (precedence, root_len) > (*best_precedence, *best_len)
                }
                None => true,
            };
            if better {
                winners.insert(record.plugin_id.clone(), (precedence, root_len, id.clone()));
            }
        }
        let winner_ids: HashSet<String> = winners.into_values().map(|(_, _, id)| id).collect();
        drop(index);
        self.plugin_entries
            .lock()
            .unwrap()
            .iter()
            .filter(|entry| winner_ids.contains(&entry.origin.id))
            .cloned()
            .collect()
    }

    pub(crate) async fn transcript_path(&self, session_id: &str) -> Option<String> {
        let service = self.transcript.as_ref()?;
        let session_id = SessionId::from(session_id.to_owned());
        let value = service
            .call_async(move |lease, _| async move {
                lease
                    .call_async(move |service| {
                        let session_id = session_id.clone();
                        async move { service.api.get_transcript_path(&session_id).await }
                    })
                    .await
            })
            .await
            .ok()?
            .ok()?;
        value.map(|path| path.to_string_lossy().into_owned())
    }

    fn spill_context(
        &self,
        session: &str,
        result: &mut HookResult,
        limit: Option<usize>,
    ) -> Result<(), HookError> {
        use std::io::Write;
        if limit == Some(0) {
            return Ok(());
        }
        let Some(context) = result
            .additional_context
            .as_ref()
            .filter(|text| text.chars().count() > limit.unwrap_or(CONTEXT_INLINE_LIMIT_CHARS))
        else {
            return Ok(());
        };
        let directory = {
            let mut artifacts = self.artifacts.lock().unwrap();
            if !artifacts.contains_key(session) {
                artifacts.insert(
                    session.into(),
                    Arc::new(
                        crate::lifecycle::context::ContextDirectory::new().map_err(|_| {
                            HookError::Execution("context artifact directory unavailable".into())
                        })?,
                    ),
                );
            }
            artifacts.get(session).unwrap().clone()
        };
        if !directory.reserve(context.len() as u64) {
            result.additional_context = Some(context.chars().take(CONTEXT_PREVIEW_CHARS).collect());
            result.diagnostics.push("hook.context.disk_full".into());
            agent_telemetry::event!(Warn, "hook.context.disk_full");
            tracing::warn!("hook.context.disk_full");
            return Ok(());
        }
        let mut file = tempfile::NamedTempFile::new_in(directory.path())
            .map_err(|_| HookError::Execution("context artifact creation failed".into()))?;
        file.write_all(context.as_bytes())
            .map_err(|_| HookError::Execution("context artifact write failed".into()))?;
        let (file, path) = file
            .keep()
            .map_err(|_| HookError::Execution("context artifact persistence failed".into()))?;
        drop(file);
        let preview: String = context.chars().take(CONTEXT_PREVIEW_CHARS).collect();
        result.additional_context = Some(format!("{}\nHook output: {}", preview, path.display()));
        result.context_artifact = Some(path);
        Ok(())
    }
    fn filter_output(
        result: &mut HookResult,
        level: HookLevel,
        grants: HookGrants,
        decision_only: bool,
    ) {
        if !result.succeeded {
            result.environment_script = None;
            result.env_delta = None;
        }
        if result
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic == "hook.invalid_permission_decision")
        {
            agent_telemetry::event!(Warn, "hook.invalid_permission_decision");
            tracing::warn!("hook.invalid_permission_decision");
        }
        if level == HookLevel::Project {
            if !grants.allow && result.decision == Some(HookDecision::Allow) {
                result.decision = None;
                result.diagnostics.push("grant.missing:allow".into());
            }
            if !grants.rewrite {
                let input = result.updated_input.take().is_some();
                let output = result.updated_tool_output.take().is_some();
                let mcp_output = result.updated_mcp_tool_output.take().is_some();
                if input || output || mcp_output {
                    result.diagnostics.push("grant.missing:rewrite".into());
                }
            }
            if !grants.rewrite {
                let initial = result.effects.initial_user_message.take();
                result.effects = HookEffects::default();
                result.effects.initial_user_message = initial;
            }
            if !grants.context {
                result.effects.initial_user_message = None;
            }
            if !grants.environment {
                result.env_delta = None;
            }
            if !grants.environment && result.environment_script.take().is_some() {
                result.diagnostics.push("grant.missing:environment".into());
            }
            if !grants.context && result.additional_context.take().is_some() {
                result.diagnostics.push("grant.missing:context".into());
            }
        }
        if decision_only {
            result.effects = HookEffects::default();
            result.context_artifact = None;
            result.updated_input = None;
            result.updated_tool_output = None;
            result.updated_mcp_tool_output = None;
            result.additional_context = None;
            result.environment_script = None;
            result.env_delta = None;
            result.system_message = None;
            result.stop_reason = None;
            result.worktree_path = None;
            result.stop_loop = false;
        }
    }

    fn batch_budget(
        request: &ExecuteCodeAgentHookRequest,
        snapshot: &crate::config::Snapshot,
    ) -> Duration {
        match request.hook_name.as_str() {
            "SessionEnd" => snapshot
                .entries
                .iter()
                .filter(|entry| entry.event == "SessionEnd")
                .filter_map(|entry| {
                    entry
                        .definition
                        .timeout_ms
                        .map(Duration::from_millis)
                        .or_else(|| entry.definition.timeout.map(Duration::from_secs))
                        .map(|timeout| {
                            timeout.min(Duration::from_secs(
                                if entry.origin.dialect == HookDialect::Codex {
                                    3
                                } else {
                                    60
                                },
                            ))
                        })
                })
                .max()
                .unwrap_or(Duration::from_millis(SESSION_END_BUDGET_MS))
                .max(Duration::from_millis(SESSION_END_BUDGET_MS)),
            "MessageDisplay" => Duration::from_secs(10),
            "UserPromptSubmit" => Duration::from_secs(30),
            _ => request.budget,
        }
        .min(request.budget)
    }

    async fn run_entry(
        self: &Arc<Self>,
        entry: Entry,
        request: Arc<ExecuteCodeAgentHookRequest>,
        admission: crate::exec::quota::Admission,
        generation: u64,
        deadline: Option<Instant>,
        mut session: watch::Receiver<bool>,
    ) -> HookResult {
        let started = Instant::now();
        // Rechecking the same guard on the final input must neither consume nor obey normal once
        // state; otherwise an earlier successful rewrite phase could bypass its final decision.
        let once = entry.definition.once && !request.decision_only;
        let key = (request.session_id.clone(), entry.id.clone());
        let once_serial = once.then(|| {
            self.once_running
                .lock()
                .unwrap()
                .entry(key.clone())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
                .clone()
        });
        let skipped = AtomicBool::new(false);
        let executing = AtomicBool::new(false);
        let scope_status = session.clone();
        let operation = async {
            // Never hold a serial lock while waiting for an already-reserved quota ticket:
            // its owner may itself be waiting for that same lock.
            let _permit = admission.wait().await?;
            let _once_guard = match &once_serial {
                Some(serial) => Some(serial.lock().await),
                None => None,
            };
            if once && self.once.lock().unwrap().contains(&key) {
                skipped.store(true, Ordering::Release);
                return Ok(HookResult::default());
            }
            let environment_event = !request.decision_only
                && matches!(entry.definition.handler, HookHandler::Command { .. })
                && matches!(
                    request.hook_name.as_str(),
                    "Setup" | "SessionStart" | "CwdChanged" | "FileChanged"
                );
            let environment_lock = environment_event.then(|| {
                self.environment_locks
                    .lock()
                    .unwrap()
                    .entry(request.session_id.clone())
                    .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
                    .clone()
            });
            let _environment_guard = match &environment_lock {
                Some(lock) => Some(lock.lock().await),
                None => None,
            };
            let environment_directory = if environment_event {
                let mut directories = self.environments.lock().unwrap();
                if !directories.contains_key(&request.session_id) {
                    let directory = tempfile::tempdir().map_err(|_| {
                        HookError::Execution("environment directory unavailable".into())
                    })?;
                    std::fs::write(directory.path().join("environment.sh"), "")
                        .map_err(|_| HookError::Execution("environment file unavailable".into()))?;
                    directories.insert(request.session_id.clone(), Arc::new(directory));
                }
                directories.get(&request.session_id).cloned()
            } else {
                None
            };
            let _command = if matches!(entry.definition.handler, HookHandler::Command { .. }) {
                Some(
                    self.commands
                        .acquire()
                        .await
                        .map_err(|_| HookError::Retired)?,
                )
            } else {
                None
            };
            if *scope_status.borrow() {
                return Err(HookError::Retired);
            }
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                return Err(HookError::Timeout);
            }
            executing.store(true, Ordering::Release);
            let mut call = HookInvocation {
                environment_file: environment_directory
                    .as_ref()
                    .map(|directory| directory.path().join("environment.sh")),
                origin: entry.origin.clone(),
                definition: entry.definition.clone(),
                request: (*request).clone(),
                deadline: deadline.map(Instant::into_std),
            };
            if call.origin.dialect == HookDialect::Codex {
                let tool = call
                    .request
                    .input
                    .get("tool_name")
                    .and_then(serde_json::Value::as_str);
                if let Some(name) = match tool {
                    Some("Write" | "Edit") => Some("apply_patch"),
                    Some("Agent") => Some("spawn_agent"),
                    _ => None,
                } {
                    call.request.input["tool_name"] = name.into();
                }
            }
            let grants = self.host.authorize(&call).await?;
            if *scope_status.borrow() {
                return Err(HookError::Retired);
            }
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                return Err(HookError::Timeout);
            }
            if !grants.environment {
                call.environment_file = None;
            }
            let output = match &call.definition.handler {
                HookHandler::Callback { callback } => {
                    let output = self.host.callback(&call, callback).await?;
                    let value = match (output, callback.mode) {
                        (CallbackOutput::Boolean(true), CallbackMode::Boolean)
                        | (CallbackOutput::Detached, CallbackMode::Full) => serde_json::json!({}),
                        (CallbackOutput::Boolean(false), CallbackMode::Boolean) => {
                            serde_json::json!({"decision":"block","reason":callback.error_msg})
                        }
                        (
                            CallbackOutput::Full(value),
                            CallbackMode::Full | CallbackMode::SdkProxy,
                        ) => value,
                        (CallbackOutput::Detached, CallbackMode::SdkProxy) => {
                            return Err(HookError::Unavailable(
                                "callback control channel closed".into(),
                            ));
                        }
                        _ => {
                            return Err(HookError::Invalid("callback output mode mismatch".into()));
                        }
                    };
                    HookRawOutput {
                        exit_code: 0,
                        stdout: value.to_string(),
                        stderr: String::new(),
                        environment_script: None,
                    }
                }
                _ => self.host.execute(&call).await?,
            };
            if *scope_status.borrow() {
                return Err(HookError::Retired);
            }
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                return Err(HookError::Timeout);
            }
            let raw_stdout = output.stdout.clone();
            let raw_stderr = output.stderr.clone();
            let raw_exit = output.exit_code;
            let mut result = codec::decode(&call, output)?;
            Self::filter_output(
                &mut result,
                entry.origin.level,
                grants,
                request.decision_only,
            );
            self.emit_hook_execution(
                &request.session_id,
                hook_management_contracts::services::HookExecutionPayload {
                    session_id: Some(request.session_id.clone()).filter(|s| !s.is_empty()),
                    hook_id: entry
                        .definition
                        .id
                        .clone()
                        .unwrap_or_else(|| request.hook_name.clone()),
                    hook_name: request.hook_name.clone(),
                    hook_event: request.hook_name.clone(),
                    event_type: match &entry.definition.handler {
                        hook_management_contracts::HookHandler::Command { .. } => "command",
                        hook_management_contracts::HookHandler::Http { .. } => "http",
                        hook_management_contracts::HookHandler::Callback { .. } => "callback",
                        hook_management_contracts::HookHandler::Prompt { .. } => "prompt",
                        hook_management_contracts::HookHandler::Agent { .. } => "agent",
                        hook_management_contracts::HookHandler::McpTool { .. } => "mcp_tool",
                    }
                    .into(),
                    output: Some(format!("{raw_stdout}{raw_stderr}"))
                        .filter(|text| !text.is_empty()),
                    stdout: Some(raw_stdout),
                    stderr: Some(raw_stderr),
                    exit_code: Some(raw_exit),
                    outcome: Some(if result.succeeded { "ok" } else { "error" }.into()),
                },
            );
            if !request.decision_only {
                self.spill_context(
                    &request.session_id,
                    &mut result,
                    if entry.origin.dialect == HookDialect::Codex {
                        entry
                            .definition
                            .additional_context_limit
                            .map(|tokens| tokens.saturating_mul(4))
                    } else {
                        None
                    },
                )?;
                if let (Some(path), Some(script)) =
                    (&call.environment_file, &result.environment_script)
                    && result.succeeded
                {
                    let phase = match request.hook_name.as_str() {
                        "Setup" => 0,
                        "SessionStart" => 1,
                        "CwdChanged" => 2,
                        _ => 3,
                    };
                    let mut all = self.environment_scripts.lock().unwrap();
                    let mut phases = all.get(&request.session_id).cloned().unwrap_or_default();
                    let bytes = phases.values().map(String::len).sum::<usize>() + script.len() + 4;
                    if bytes > 1024 * 1024 {
                        return Err(HookError::Execution(
                            "environment output limit exceeded".into(),
                        ));
                    }
                    let phase = phases.entry(phase).or_default();
                    if !phase.is_empty() && !phase.ends_with('\n') {
                        phase.push('\n');
                    }
                    phase.push_str(script);
                    let ordered = phases.values().cloned().collect::<Vec<_>>().join("\n");
                    crate::environment::replace(path, &ordered)?;
                    all.insert(request.session_id.clone(), phases.clone());
                    result.environment_script = Some(ordered);
                }
            }
            if let Some(delta) = &result.env_delta {
                self.env_deltas
                    .lock()
                    .unwrap()
                    .entry(request.session_id.clone())
                    .or_default()
                    .extend(delta.clone());
            }
            if once && result.succeeded && result.non_blocking_error.is_none() {
                self.once.lock().unwrap().insert(key.clone());
            }
            Ok(result)
        };
        let event = registry::canonical_event(&request.hook_name);
        let decision_only = request.decision_only;
        let span = tracing::info_span!("codeagent.hook", event, generation, decision_only);
        let operation = std::panic::AssertUnwindSafe(operation.instrument(span))
            .catch_unwind()
            .map(|result| {
                result.unwrap_or_else(|_| Err(HookError::Execution("hook.internal_panic".into())))
            });
        tokio::pin!(operation);
        let outcome = tokio::select! {
            biased;
            _=self.cancellation.cancelled()=>Err(HookError::Retired),
            _=session.wait_for(|closed|*closed)=>Err(HookError::Retired),
            result=async { match deadline {
                Some(deadline) => match timeout_at(deadline,&mut operation).await {
                    Ok(result)=>result,
                    Err(_)=>Err(HookError::Timeout)
                },
                None => operation.await
            } }=>result,
        };
        if skipped.load(Ordering::Acquire) {
            return HookResult::default();
        }
        let mut result = outcome.unwrap_or_else(|error| HookResult {
            security_denied: matches!(error, HookError::Denied(_)),
            non_blocking_error: Some(error.to_string()),
            decision: None,
            diagnostics: vec![format!(
                "{}: {}",
                match &error {
                    HookError::Unavailable(_) => "dependency_missing",
                    HookError::Denied(_) => "security.denied",
                    HookError::Timeout => "timeout",
                    HookError::Overload => "overload",
                    HookError::Retired => "cancelled",
                    HookError::Invalid(_) => "invalid_config",
                    HookError::Execution(_) => "non_blocking_error",
                },
                error
            )],
            ..Default::default()
        });
        if result
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.starts_with("cancelled:"))
        {
            result.diagnostics.push(
                if executing.load(Ordering::Acquire) {
                    "cancel_kind: execution_cancel"
                } else {
                    "cancel_kind: queue_cancel"
                }
                .into(),
            );
        }
        result.hook_id = entry.id.clone();
        result.origin_id = entry.origin.id.clone();
        result.provenance = Some(entry.origin.clone());
        let record = HookExecutionRecord {
            invocation_id: request.invocation_id.clone().unwrap_or_default(),
            hook_id: result.hook_id.clone(),
            source_id: result.origin_id.clone(),
            event: request.hook_name.clone(),
            handler_type: match entry.definition.handler {
                HookHandler::Command { .. } => "command",
                HookHandler::Http { .. } => "http",
                HookHandler::Prompt { .. } => "prompt",
                HookHandler::Agent { .. } => "agent",
                HookHandler::McpTool { .. } => "mcp_tool",
                HookHandler::Callback { .. } => "callback",
            }
            .into(),
            generation,
            elapsed_ms: started.elapsed().as_millis().min(u64::MAX as u128) as u64,
            outcome: if result.decision == Some(HookDecision::Deny) {
                HookOutcome::Blocked
            } else if !result.succeeded || result.non_blocking_error.is_some() {
                HookOutcome::Failed
            } else {
                HookOutcome::Success
            },
            diagnostic_count: result.diagnostics.len(),
            security_denied: result.security_denied,
            // Exit status is metadata. Command text and paths are never reported.
            exit_code: result.exit_code,
        };
        if !matches!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self
                .reports
                .try_emit(record))),
            Ok(Ok(()))
        ) {
            agent_telemetry::event!(Warn, "hook.report.dropped");
            tracing::warn!("hook.report.dropped");
        }

        agent_telemetry::event!(Debug, "Hook execution completed.");
        tracing::debug!(event, decision = ?result.decision, diagnostic_count = result.diagnostics.len(), "Hook execution completed.");
        result
    }

    async fn run(
        self: Arc<Self>,
        mut request: ExecuteCodeAgentHookRequest,
    ) -> Result<HookBatchResult, HookError> {
        self.available()?;
        let started = Instant::now();
        if let Some(event) = registry::canonical_event(&request.hook_name) {
            request.hook_name = event.into();
        }
        request.invocation_id.get_or_insert_with(|| {
            format!(
                "hook-{}",
                self.invocation_counter.fetch_add(1, Ordering::Relaxed)
            )
        });
        if !request.cwd.is_absolute() || !request.input.is_object() {
            return Err(HookError::Invalid(
                "absolute cwd and object input required".into(),
            ));
        }
        self.inject_common(&mut request.input, &request.session_id)
            .await;
        if !request.decision_only && request.recheck.is_none() && request.session_id.is_empty() {
            let _ = self.prepare_settings(None, &request.cwd, false).await;
        }
        let current = self.store.current(
            &request.cwd,
            &request.session_id,
            self.disabled.load(Ordering::Acquire),
        );
        let mut snapshot = (*current).clone();
        if !snapshot.settings_disabled {
            let plugin = self.managed_plugin_entries(&request.cwd, false);
            if !plugin.is_empty() {
                snapshot.generation = snapshot
                    .generation
                    .max(self.plugin_generation.load(Ordering::Acquire));
                snapshot.entries.extend(plugin);
            }
        }
        if request
            .recheck
            .as_ref()
            .is_some_and(|target| target.generation != snapshot.generation)
        {
            return Err(HookError::Retired);
        }
        let mut batch = HookBatchResult {
            generation: snapshot.generation,
            diagnostics: snapshot.diagnostics.clone(),
            ..Default::default()
        };
        if snapshot.entries.is_empty() {
            return Ok(batch);
        }
        let mut receiver = self.session_status(&request.session_id)?;
        request.input["session_id"] = request.session_id.clone().into();
        request.input["process_id"] = request.session_id.clone().into();
        request.input["cwd"] = request.cwd.to_string_lossy().to_string().into();
        request.input["hook_event_name"] = request.hook_name.clone().into();
        if !request.session_id.is_empty()
            && request.input.get("transcript_path").is_none()
            && let Some(path) = self.transcript_path(&request.session_id).await
        {
            request.input["transcript_path"] = serde_json::Value::String(path);
        }
        if !request.session_id.is_empty()
            && request.input.get("permission_mode").is_none()
            && let Some(mode) = self.permission_mode(&request.session_id).await
        {
            request.input["permission_mode"] = serde_json::Value::String(mode);
        }
        let budget = Self::batch_budget(&request, &snapshot);
        let deadline = started
            .checked_add(budget)
            .ok_or_else(|| HookError::Invalid("budget overflow".into()))?;
        let trusted = tokio::select! {
            _=self.cancellation.cancelled()=>return Err(HookError::Retired),
            _=receiver.wait_for(|closed|*closed)=>return Err(HookError::Retired),
            result=timeout_at(deadline,self.host.workspace_trusted(&request))=>result.map_err(|_|HookError::Timeout)??,
        };
        if !trusted {
            batch.diagnostics.push("hook.workspace_untrusted".into());
            return Ok(batch);
        }
        let mut selected = Vec::new();
        for entry in &snapshot.entries {
            if entry.event != request.hook_name || entry.origin.level == HookLevel::Managed {
                continue;
            }
            if snapshot.settings_disabled && entry.origin.kind == HookSourceKind::Builtin {
                agent_telemetry::event!(Debug, "hook.config.disable_all_hooks_partial");
                tracing::debug!("hook.config.disable_all_hooks_partial");
            }
            if request
                .recheck
                .as_ref()
                .is_some_and(|target| target.hook_id != entry.id)
            {
                continue;
            }
            if entry.origin.level == HookLevel::Project && entry.origin.cwd != request.cwd {
                continue;
            }
            if entry
                .origin
                .session_id
                .as_ref()
                .is_some_and(|session| session != &request.session_id)
            {
                continue;
            }
            if !registry::trigger_available(&entry.event) {
                continue;
            }
            let matched = tokio::select! {
                _=self.cancellation.cancelled()=>return Err(HookError::Retired),
                _=receiver.wait_for(|closed|*closed)=>return Err(HookError::Retired),
                result=timeout_at(deadline,crate::config::matcher::matches(entry,&request,self.host.as_ref(),&mut batch.diagnostics))=>result.map_err(|_|HookError::Timeout)??,
            };
            if !matched {
                continue;
            }
            crate::config::matcher::guard_external_effects(&entry.event)?;
            if let Some(rule) = &entry.definition.condition {
                if !matches!(
                    entry.event.as_str(),
                    "PreToolUse" | "PostToolUse" | "PostToolUseFailure" | "PermissionRequest"
                ) {
                    continue;
                }
                let matched = if request.decision_only {
                    crate::config::prefilter::evaluate(rule, &request.input).unwrap_or_else(|()| {
                        batch.diagnostics.push("hook.recheck.if_unsafe".into());
                        agent_telemetry::event!(Warn, "hook.recheck.if_unsafe");
                        tracing::warn!("hook.recheck.if_unsafe");
                        false
                    })
                } else {
                    let result = tokio::select! {
                        _=self.cancellation.cancelled()=>return Err(HookError::Retired),
                        _=receiver.wait_for(|closed|*closed)=>return Err(HookError::Retired),
                        result=timeout_at(deadline,std::panic::AssertUnwindSafe(async{self.host.condition(rule,&request.input).await}).catch_unwind())=>result,
                    };
                    matches!(result, Ok(Ok(Ok(true))))
                };
                if !matched {
                    continue;
                }
            }
            if request.decision_only
                && (entry.event == "WorktreeCreate"
                    || !matches!(&entry.definition.handler,HookHandler::Callback{callback} if callback.mode!=CallbackMode::SdkProxy))
            {
                batch
                    .diagnostics
                    .push("hook.recheck.side_effect_blocked".into());
                batch.diagnostics.push("dependency_missing".into());
                continue;
            }
            selected.push(entry.clone());
        }
        if Instant::now() >= deadline {
            return Err(HookError::Timeout);
        }
        let admissions = self.inflight.admit(&request.session_id, selected.len())?;
        let request = Arc::new(request);
        let jobs = FuturesUnordered::new();
        for (entry, admission) in selected.into_iter().zip(admissions) {
            let engine = self.clone();
            let req = request.clone();
            let mut session = receiver.clone();
            let generation = snapshot.generation;
            let timeout = entry
                .definition
                .timeout_ms
                .map(Duration::from_millis)
                .or_else(|| entry.definition.timeout.map(Duration::from_secs))
                .unwrap_or_else(|| self.defaults.for_handler(&entry.definition.handler));
            let timeout = if entry.origin.dialect == HookDialect::Codex
                && matches!(req.hook_name.as_str(), "SessionEnd" | "Interrupt")
            {
                timeout.min(Duration::from_secs(
                    if entry.definition.timeout.is_some() || entry.definition.timeout_ms.is_some() {
                        3
                    } else {
                        1
                    },
                ))
            } else {
                timeout
            };
            let local = Instant::now()
                .checked_add(timeout)
                .ok_or_else(|| HookError::Invalid("timeout overflow".into()))?
                .min(deadline);
            let background = !req.decision_only
                && (entry.definition.background || entry.definition.async_rewake);
            if background && !(entry.definition.async_rewake && req.non_interactive) {
                let mut tasks = self.tasks.lock().unwrap();
                self.available()?;
                tasks.retain(|task| !task.is_finished());
                tasks.push(tokio::spawn(async move {
                    // Compatibility with the original plugin: ordinary async intentionally ignores
                    // handler and foreground deadlines; session/generation cancellation still applies.
                    let unbounded = entry.definition.background && !entry.definition.async_rewake;
                    let rewake = entry.definition.async_rewake;
                    let mut result = engine
                        .run_entry(
                            entry,
                            req.clone(),
                            admission,
                            generation,
                            if unbounded { None } else { Some(local) },
                            session.clone(),
                        )
                        .await;
                    if *session.borrow() || engine.cancellation.is_cancelled() {
                        return;
                    }
                    if rewake {
                        if result.wake_session {
                            result.additional_context = result.reason.take();
                            result.decision = None;
                            result.updated_input = None;
                            result.stop_loop = false;
                            engine.notifications.enqueue(&req, result, &session);
                        }
                    } else {
                        result.wake_session = false;
                        result.decision = None;
                        result.updated_input = None;
                        result.updated_tool_output = None;
                        result.updated_mcp_tool_output = None;
                        result.stop_loop = false;
                        result.env_delta = None;
                        result.environment_script = None;
                        result.effects = HookEffects::default();
                        if result.additional_context.is_some() || result.system_message.is_some() {
                            let _ = tokio::select! {
                                _=engine.cancellation.cancelled()=>Ok(()),
                                _=session.wait_for(|closed|*closed)=>Ok(()),
                                result=engine.host.deliver(&req,result)=>result,
                            };
                        }
                    }
                }));
            } else {
                jobs.push(async move {
                    let rewake = entry.definition.async_rewake && !req.decision_only;
                    let mut result = engine
                        .run_entry(
                            entry,
                            req.clone(),
                            admission,
                            generation,
                            Some(local),
                            session.clone(),
                        )
                        .await;
                    if rewake {
                        if result.wake_session
                            && !*session.borrow()
                            && !engine.cancellation.is_cancelled()
                        {
                            result.additional_context = result.reason.take();
                            result.decision = None;
                            result.updated_input = None;
                            result.stop_loop = false;
                            engine.notifications.enqueue(&req, result.clone(), &session);
                        }
                        result.decision = None;
                        result.updated_input = None;
                        result.additional_context = None;
                        result.system_message = None;
                        result.stop_loop = false;
                        result.wake_session = false;
                    }
                    result
                });
            }
        }
        // Stream completion order is part of the CodeAgent protocol; join_all preserves declaration
        // order, so use FuturesUnordered and merge as each completed entry arrives.
        let mut jobs = jobs;
        while let Some(result) = jobs.next().await {
            merge::collect(&request.hook_name, &mut batch, result);
        }
        merge::finish(&request.hook_name, &mut batch);
        restrict_managed_plugin_batch(&mut batch);
        self.available()?;
        if *receiver.borrow() {
            return Err(HookError::Retired);
        }
        if request.hook_name == "Stop" {
            let mut counts = self.stop_continue.lock().unwrap();
            if batch.decision == Some(HookDecision::Deny) {
                let count = counts.entry(request.session_id.clone()).or_insert(0);
                *count += 1;
                if *count > 8 {
                    batch.decision = Some(HookDecision::Allow);
                    batch.updated_input = None;
                    batch.blocking_errors.clear();
                    batch.outcome = HookOutcome::Success;
                    batch.diagnostics.push("hook.stop_continue_cap".into());
                }
            } else {
                counts.remove(&request.session_id);
            }
        }
        if request.hook_name == "PostToolUse" {
            self.stop_continue
                .lock()
                .unwrap()
                .remove(&request.session_id);
        }
        if hook_output_reportable_for_sse(&request.hook_name, &batch) {
            self.emit_hook_output(
                &request.session_id,
                hook_management_contracts::services::HookOutputPayload {
                    session_id: Some(request.session_id.clone()).filter(|s| !s.is_empty()),
                    source: hook_output_source(&request.hook_name).into(),
                    output: hook_output_text(&batch),
                    succeeded: !matches!(
                        batch.outcome,
                        hook_management_contracts::HookOutcome::Failed
                    ),
                    command: snapshot
                        .entries
                        .first()
                        .and_then(|e| match &e.definition.handler {
                            hook_management_contracts::HookHandler::Command { command, .. } => {
                                Some(command.clone())
                            }
                            _ => None,
                        })
                        .filter(|c| !c.is_empty()),
                    blocked: Some(
                        batch.decision == Some(hook_management_contracts::HookDecision::Deny)
                            || !batch.blocking_errors.is_empty(),
                    ),
                },
            );
        }
        Ok(batch)
    }
}

#[cfg(test)]
#[path = "../../tests/unit/exec/runner.rs"]
mod tests;

#[derive(Clone)]
pub struct HooksHandle(pub Arc<HooksEngine>);
impl CodeAgentHooks for HooksHandle {
    fn initialize_workspace_session<'a>(
        &'a self,
        session_id: String,
        binding: configuration_and_feature_flags_contracts::settings::WorkspaceBinding,
    ) -> HookFuture<'a, u64> {
        Box::pin(async move {
            self.0
                .load_settings(Some(&session_id), binding, SettingsLoad::IfMissing)
                .await
        })
    }

    fn prepare_settings<'a>(
        &'a self,
        cwd: &'a std::path::Path,
        session_id: &'a str,
    ) -> HookFuture<'a, ()> {
        Box::pin(async move {
            self.0
                .prepare_settings((!session_id.is_empty()).then_some(session_id), cwd, false)
                .await
        })
    }

    fn replace(&self, registrations: Vec<HookRegistration>) -> Result<u64, HookError> {
        self.0.available()?;
        self.0.store.replace(HookScope::Global, registrations)
    }
    fn register(
        &self,
        scope: HookScope,
        registrations: Vec<HookRegistration>,
    ) -> Result<HookDisposer, HookError> {
        self.0.available()?;
        self.0.store.register(scope, registrations)
    }
    fn unregister(&self, scope: HookScope, selector: HookSelector) -> Result<(), HookError> {
        self.0.available()?;
        self.0.store.unregister(scope, selector)
    }
    fn replace_scope(
        &self,
        scope: HookScope,
        registrations: Vec<HookRegistration>,
    ) -> Result<u64, HookError> {
        self.0.available()?;
        self.0.store.replace(scope, registrations)
    }
    fn end_session(&self, session_id: &str) -> Result<(), HookError> {
        self.0.available()?;
        let mut sessions = self.0.sessions.lock().unwrap();
        if let Some(sender) = sessions.remove(session_id) {
            let _ = sender.send(true);
        }
        self.0.stop_continue.lock().unwrap().remove(session_id);
        self.0.pending_stops.clear(session_id);
        self.0.store.end_session(session_id);
        self.0.notifications.end_session(session_id);
        self.0
            .environment_scripts
            .lock()
            .unwrap()
            .remove(session_id);
        self.0.env_deltas.lock().unwrap().remove(session_id);
        self.0
            .once_running
            .lock()
            .unwrap()
            .retain(|(session, _), _| session != session_id);
        self.0.artifacts.lock().unwrap().remove(session_id);
        self.0.environments.lock().unwrap().remove(session_id);
        self.0.environment_locks.lock().unwrap().remove(session_id);
        self.0
            .once
            .lock()
            .unwrap()
            .retain(|(session, _)| session != session_id);
        Ok(())
    }
    fn set_disabled(&self, disabled: bool) -> Result<(), HookError> {
        self.0.available()?;
        self.0.disabled.store(disabled, Ordering::Release);
        Ok(())
    }
    fn register_plugin(
        &self,
        source: PluginHookSource,
        registrations: Vec<HookRegistration>,
    ) -> Result<PluginHookRegistration, HookError> {
        self.0.register_plugin(source, registrations)
    }
    fn unregister_plugin(&self, source_id: &str, token: u64) -> Result<bool, HookError> {
        self.0.unregister_plugin(source_id, token)
    }
    fn prune_plugin_sources(
        &self,
        owner_lease: &str,
        keep: Vec<String>,
    ) -> Result<usize, HookError> {
        self.0.prune_plugin_sources(owner_lease, keep)
    }
    fn retire_plugin_owner(&self, owner_lease: &str) -> Result<usize, HookError> {
        self.0.retire_plugin_owner(owner_lease)
    }
    fn plugin_hooks(&self) -> Result<Vec<PluginHookIndexEntry>, HookError> {
        self.0.plugin_hooks()
    }
    fn hooks_disabled(&self, cwd: &std::path::Path, session_id: &str) -> Result<bool, HookError> {
        self.0.available()?;
        Ok(self.0.disabled.load(Ordering::Acquire)
            || self
                .0
                .store
                .current(cwd, session_id, self.0.disabled.load(Ordering::Acquire))
                .settings_disabled)
    }
    fn event_catalog(&self) -> Vec<HookEventMetadata> {
        // `/hooks` uses the legacy SDK catalog order. MessageDisplay and
        // extension-only events stay executable but are not advertised.
        hook_management_contracts::LEGACY_EVENTS
            .iter()
            .map(|event| HookEventMetadata {
                event: (*event).into(),
                trigger_available: registry::trigger_available(event),
                can_block: matches!(
                    *event,
                    "PreToolUse"
                        | "PermissionRequest"
                        | "UserPromptSubmit"
                        | "PreCompact"
                        | "ConfigChange"
                        | "Stop"
                        | "SubagentStop"
                        | "TeammateIdle"
                        | "TaskCreated"
                        | "TaskCompleted"
                        | "Elicitation"
                        | "ElicitationResult"
                        | "WorktreeRemove"
                        | "WorktreeCreate"
                ),
            })
            .collect()
    }
    fn list(&self, cwd: &std::path::Path, session_id: &str) -> Result<Vec<HookInfo>, HookError> {
        self.0.available()?;
        let listed = self
            .0
            .store
            .listing(cwd, session_id, self.0.disabled.load(Ordering::Acquire));
        let mut snapshot = (*listed).clone();
        let plugin = self.0.managed_plugin_entries(cwd, true);
        if !plugin.is_empty() {
            snapshot.generation = snapshot
                .generation
                .max(self.0.plugin_generation.load(Ordering::Acquire));
            snapshot.entries.extend(plugin);
        }
        Ok(snapshot
            .entries
            .iter()
            .filter(|entry| {
                (entry.origin.level != HookLevel::Project
                    || entry.origin.cwd == cwd
                    || (entry.origin.id.starts_with("plugin:")
                        && cwd.starts_with(&entry.origin.cwd)))
                    && entry
                        .origin
                        .session_id
                        .as_ref()
                        .is_none_or(|id| id == session_id)
            })
            .filter(|entry| legacy_event_listed(&entry.event))
            .filter(|entry| !matches!(entry.definition.handler, HookHandler::Callback { .. }))
            .map(|entry| HookInfo {
                config: hook_list_metadata(
                    &serde_json::to_value(&entry.definition).expect("serializable hook definition"),
                ),
                plugin_name: (entry.origin.kind == HookSourceKind::Plugin).then(|| {
                    self.0
                        .plugin_index
                        .lock()
                        .unwrap()
                        .get(&entry.origin.id)
                        .map(|record| record.plugin_id.clone())
                        .unwrap_or_else(|| entry.origin.id.clone())
                }),
                unavailable_reason: (!registry::trigger_available(&entry.event)).then(|| {
                    if entry.origin.dialect != HookDialect::CodeAgent
                        || EVENTS.contains(&entry.event.as_str())
                    {
                        "hook.trigger_unavailable".into()
                    } else {
                        "hook.event_not_triggered".into()
                    }
                }),
                matcher: entry.matcher.clone(),
                source: entry.origin.kind,
                handler_type: match entry.definition.handler {
                    HookHandler::Command { .. } => "command",
                    HookHandler::Http { .. } => "http",
                    HookHandler::Prompt { .. } => "prompt",
                    HookHandler::Agent { .. } => "agent",
                    HookHandler::McpTool { .. } => "mcp_tool",

                    HookHandler::Callback { .. } => "callback",
                }
                .into(),
                id: entry.id.clone(),
                event: entry.event.clone(),
                origin_id: entry.origin.id.clone(),
                level: entry.origin.level,
                trigger_available: registry::trigger_available(&entry.event),
                enabled: !(snapshot.settings_disabled
                    && (entry.origin.kind == HookSourceKind::Settings
                        || entry.origin.id.starts_with("plugin:"))
                    && entry.origin.level != HookLevel::Managed),
            })
            .collect())
    }
    fn execute<'a>(
        &'a self,
        request: ExecuteCodeAgentHookRequest,
    ) -> HookFuture<'a, HookBatchResult> {
        Box::pin(
            std::panic::AssertUnwindSafe(self.0.clone().run(request))
                .catch_unwind()
                .map(|result| {
                    result.unwrap_or_else(|_| {
                        Ok(HookBatchResult {
                            outcome: HookOutcome::Failed,
                            diagnostics: vec!["hook.internal_panic".into()],
                            ..Default::default()
                        })
                    })
                }),
        )
    }
}

fn legacy_event_listed(event: &str) -> bool {
    hook_management_contracts::LEGACY_EVENTS.contains(&event)
}

/// 批次里是否有值得向客户端展示的事实。
///
/// 只认用户可见事实：阻断、失败、系统消息、停止续推、改写输入/替换工具输出与展示内容。
/// `additionalContext` / `customInstructions` 是模型侧通道，已由 `host.deliver` / `record`
/// 投递给会话与模型，不作为发布理由——否则成功且带上下文的批次会把整份内部批次 JSON
/// 当作 hook 输出广播给客户端。
fn hook_output_reportable(batch: &HookBatchResult) -> bool {
    batch.decision.is_some()
        || !batch.blocking_errors.is_empty()
        || batch.outcome != HookOutcome::Success
        || batch.stop_loop
        || batch.updated_input.is_some()
        || batch.updated_tool_output.is_some()
        || batch.updated_mcp_tool_output.is_some()
        || batch.results.iter().any(|result| {
            !result.succeeded
                || result.reason.is_some()
                || result.system_message.is_some()
                || result.effects.display_content.is_some()
        })
}

/// SSE 口径的 `session.hook_output` 触发判定。
///
/// `hook_output` 是 hook 面向用户的消息通道（3.x 由 `hook_system_message` attachment
/// 承接，Core 无消息流 attachment，用本事件等价承载）。用户可见事实与事件类型无关：
/// `systemMessage` / `displayContent`、阻断（Deny / blocking_errors）任何事件都发布。
/// 执行失败/解析错误等诊断不发布（3.x 走 debug 日志）；仅启动事件（SessionStart/
/// Setup）保留原有可展示判定。statusline 走独立路径不经此处。
fn hook_output_reportable_for_sse(hook_name: &str, batch: &HookBatchResult) -> bool {
    let has_user_message = batch
        .results
        .iter()
        .any(|result| result.system_message.is_some() || result.effects.display_content.is_some());
    let blocked = batch.decision == Some(hook_management_contracts::HookDecision::Deny)
        || !batch.blocking_errors.is_empty();
    has_user_message
        || blocked
        || (matches!(hook_name, "SessionStart" | "Setup") && hook_output_reportable(batch))
}

/// SSE 口径的 `source`：语义化来源标识而非声明式事件名。
fn hook_output_source(hook_name: &str) -> &'static str {
    match hook_name {
        "SessionStart" | "Setup" => "startup",
        _ => "hook",
    }
}

/// SSE 口径的 `output`：从批次提取人类可读文本，不序列化批次 JSON。
/// 优先 system_message，其次 display_content，最后 blocking_errors 拼接。
fn hook_output_text(batch: &HookBatchResult) -> Option<String> {
    batch
        .results
        .iter()
        .find_map(|result| result.system_message.clone())
        .or_else(|| {
            batch
                .results
                .iter()
                .find_map(|result| result.effects.display_content.clone())
        })
        .or_else(|| (!batch.blocking_errors.is_empty()).then(|| batch.blocking_errors.join("\n")))
}

/// Managed plugin hooks may only contribute decisions (never Allow), context and
/// messages. Rewrites, permission updates, effects, paths and raw errors are
/// stripped before the batch reaches callers or telemetry.
fn restrict_managed_plugin_batch(batch: &mut HookBatchResult) {
    for result in &mut batch.results {
        if !result.origin_id.starts_with("plugin:") {
            continue;
        }
        if result.decision == Some(HookDecision::Allow) {
            result.decision = None;
        }
        result.updated_input = None;
        result.updated_tool_output = None;
        result.updated_mcp_tool_output = None;
        result.permission_updates = None;
        result.worktree_path = None;
        result.environment_script = None;
        result.env_delta = None;
        result.non_blocking_error = None;
        result.diagnostics.clear();
        result.provenance = None;
        result.effects = HookEffects::default();
    }
    if batch
        .results
        .iter()
        .any(|result| result.origin_id.starts_with("plugin:"))
    {
        batch.additional_contexts = batch
            .results
            .iter()
            .filter_map(|result| result.additional_context.clone())
            .collect();
        batch.blocking_errors = batch
            .results
            .iter()
            .filter(|result| result.decision == Some(HookDecision::Deny))
            .filter_map(|result| result.reason.clone())
            .collect();
        if batch.decision == Some(HookDecision::Allow) {
            batch.decision = None;
        }
        batch.updated_input = None;
        batch.updated_tool_output = None;
        batch.updated_mcp_tool_output = None;
    }
}

struct TraceReports;
impl HookReportSink for TraceReports {
    fn try_emit(&self, record: HookExecutionRecord) -> Result<(), Box<HookExecutionRecord>> {
        agent_telemetry::event!(Debug, "Hook execution completed.");
        tracing::debug!(event = registry::canonical_event(&record.event), outcome = ?record.outcome, generation = record.generation, "Hook execution completed.");
        Ok(())
    }
}
