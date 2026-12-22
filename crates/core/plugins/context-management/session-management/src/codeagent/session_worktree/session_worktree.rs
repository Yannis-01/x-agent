use super::config::{
    WORKTREE_META_KEY, WORKTREE_PLUGIN_NAME, WorktreeSettings, load_worktree_settings,
    read_cleanup_period_days,
};
use super::propagate::propagate_worktree_assets;
use configuration_and_feature_flags_contracts::services::SettingsProvider;
use context_management_contracts::BoxFuture;
use context_management_contracts::session::SessionError;
use context_management_contracts::session::service::{SessionMetaService, SessionService};
use context_management_contracts::session::session_meta::{
    DeleteSessionMetaParams, MetaValue, SetSessionMetaParams,
};
use context_management_contracts::session::session_meta_cwd::{
    CwdChangeKind, SessionCwdChangePayload,
};
use context_management_contracts::session::session_worktree::{
    PersistedWorktreeSession, SessionWorktreeApi, SessionWorktreeEnterPayload,
    SessionWorktreeExitPayload, WorktreeError, WorktreeExitAction, WorktreeExitResponse,
    WorktreeSession,
};
use core_contracts::SessionId;
use git_contracts::{
    CreateWorktreeRequest, GitError, GitProvider, GitService, RemoveWorktreeMode,
    RemoveWorktreeRequest, RemoveWorktreeScope, validate_input_slug,
};
use hook_management_contracts::{
    ExecuteCodeAgentHookRequest, HookBatchResult, HookDecision, HookOutcome,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime};
use uuid::Uuid;

const LOG_TARGET: &str = "codeagent_session_worktree";
const MIN_STALE_AGE: Duration = Duration::from_secs(24 * 60 * 60);

/// Host seam isolating Cordis context/event resolution from core worktree orchestration.
pub trait SessionWorktreeHost: Send + Sync {
    fn is_retired(&self) -> bool {
        false
    }
    fn git(&self) -> Option<Arc<GitService>>;
    fn sessions(&self) -> Option<Arc<SessionService>>;
    fn metas(&self) -> Option<Arc<SessionMetaService>>;
    fn settings(&self) -> Option<Arc<SettingsProvider>>;
    fn is_directory_trusted<'a>(&'a self, directory: &'a Path) -> BoxFuture<'a, bool>;
    /// 三个事件都以 `EventEnvelope` 包裹：会话归属单独传入，业务属性不带 `session_id`。
    fn emit_cwd_changed(&self, session_id: &SessionId, payload: SessionCwdChangePayload);
    /// 同步刷新出口：发布 `session-management/session/cwd_change_sync` 并等待订阅方完成。
    fn emit_cwd_changed_sync<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _payload: SessionCwdChangePayload,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
    fn emit_worktree_entered(&self, session_id: &SessionId, payload: SessionWorktreeEnterPayload);
    fn emit_worktree_exited(&self, session_id: &SessionId, payload: SessionWorktreeExitPayload);
    fn dispatch_create_hook<'a>(
        &'a self,
        req: ExecuteCodeAgentHookRequest,
    ) -> BoxFuture<'a, Result<Option<HookBatchResult>, String>>;
    fn dispatch_remove_hook<'a>(
        &'a self,
        req: ExecuteCodeAgentHookRequest,
    ) -> BoxFuture<'a, Result<Option<HookBatchResult>, String>>;
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct StoredWorktreeRecord {
    original_cwd: PathBuf,
    worktree_path: PathBuf,
    worktree_name: String,
    worktree_branch: String,
    original_branch: String,
    original_head_commit: String,
    session_id: String,
    tmux_session_name: Option<String>,
    hook_based: bool,
}

impl From<&PersistedWorktreeSession> for StoredWorktreeRecord {
    fn from(value: &PersistedWorktreeSession) -> Self {
        Self {
            original_cwd: value.original_cwd.clone(),
            worktree_path: value.worktree_path.clone(),
            worktree_name: value.worktree_name.clone(),
            worktree_branch: value.worktree_branch.clone(),
            original_branch: value.original_branch.clone(),
            original_head_commit: value.original_head_commit.clone(),
            session_id: value.session_id.as_str().to_owned(),
            tmux_session_name: value.tmux_session_name.clone(),
            hook_based: value.hook_based,
        }
    }
}

impl From<StoredWorktreeRecord> for PersistedWorktreeSession {
    fn from(value: StoredWorktreeRecord) -> Self {
        Self {
            original_cwd: value.original_cwd,
            worktree_path: value.worktree_path,
            worktree_name: value.worktree_name,
            worktree_branch: value.worktree_branch,
            original_branch: value.original_branch,
            original_head_commit: value.original_head_commit,
            session_id: SessionId::from(value.session_id),
            tmux_session_name: value.tmux_session_name,
            hook_based: value.hook_based,
        }
    }
}

/// Only session data and its synchronization survive a dependency change.
#[derive(Default)]
pub(crate) struct SessionWorktreeState {
    active: RwLock<HashMap<SessionId, PersistedWorktreeSession>>,
    session_locks: Mutex<HashMap<SessionId, Arc<tokio::sync::Mutex<()>>>>,
    known_repos: RwLock<Vec<PathBuf>>,
}

/// The host, service and listeners are bound to a single application of the plugin.
pub struct SessionWorktreeManager {
    host: Arc<dyn SessionWorktreeHost>,
    state: Arc<SessionWorktreeState>,
}

impl SessionWorktreeManager {
    pub fn new(host: Arc<dyn SessionWorktreeHost>) -> Self {
        Self::with_state(host, Arc::default())
    }

    pub(crate) fn with_state(
        host: Arc<dyn SessionWorktreeHost>,
        state: Arc<SessionWorktreeState>,
    ) -> Self {
        Self { host, state }
    }

    fn ensure_running(&self) -> Result<(), WorktreeError> {
        if self.host.is_retired() {
            return Err(WorktreeError::Io("session worktree service retired".into()));
        }
        Ok(())
    }

    fn session_mutex(&self, session_id: &SessionId) -> Arc<tokio::sync::Mutex<()>> {
        let mut guard = self
            .state
            .session_locks
            .lock()
            .expect("session_locks poisoned");
        Arc::clone(
            guard
                .entry(session_id.clone())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
        )
    }

    async fn begin_change(
        &self,
        session_id: &SessionId,
    ) -> Result<tokio::sync::OwnedMutexGuard<()>, WorktreeError> {
        self.ensure_running()?;
        let guard = self.session_mutex(session_id).lock_owned().await;
        // A caller may have queued just before its service was withdrawn. Once
        // admitted, finish the Git/CWD/metadata change under this same session lock.
        self.ensure_running()?;
        Ok(guard)
    }

    /// 会话存在性：工作树是会话的附属资源，不存在的 ID 不建目录、不切分支。
    ///
    /// 判定失败（转录后端故障）不当作「会话不存在」，按 IO 错误上报，避免把故障说成 404。
    async fn ensure_session_exists(&self, session_id: &SessionId) -> Result<(), WorktreeError> {
        let sessions = self
            .host
            .sessions()
            .ok_or_else(|| WorktreeError::Io("session service unavailable".into()))?;
        match sessions.api.session_exists(session_id).await {
            Ok(true) => sessions
                .api
                .open_session(session_id, None, None)
                .await
                .map(|_| ())
                .map_err(|error| match error {
                    SessionError::NotFound => WorktreeError::SessionNotFound,
                    other => WorktreeError::Io(format!("session restore failed: {other:?}")),
                }),
            Ok(false) => Err(WorktreeError::SessionNotFound),
            Err(error) => Err(WorktreeError::Io(format!(
                "session existence check failed: {error:?}"
            ))),
        }
    }

    pub fn active_snapshot(&self, session_id: &SessionId) -> Option<PersistedWorktreeSession> {
        self.state
            .active
            .read()
            .ok()
            .and_then(|map| map.get(session_id).cloned())
    }

    pub fn active_session_ids(&self) -> Vec<SessionId> {
        self.state
            .active
            .read()
            .ok()
            .map(|map| map.keys().cloned().collect())
            .unwrap_or_default()
    }

    fn record_known_repo(&self, repo_root: PathBuf) {
        if let Ok(mut guard) = self.state.known_repos.write()
            && !guard.contains(&repo_root)
        {
            guard.push(repo_root);
        }
    }

    fn set_active(&self, persisted: PersistedWorktreeSession) {
        if let Ok(mut guard) = self.state.active.write() {
            guard.insert(persisted.session_id.clone(), persisted);
        }
    }

    fn clear_active(&self, session_id: &SessionId) {
        if let Ok(mut guard) = self.state.active.write() {
            guard.remove(session_id);
        }
    }

    fn switch_cwd(&self, session_id: &SessionId, target: &Path) -> Result<PathBuf, WorktreeError> {
        validate_directory(target)?;
        self.host
            .sessions()
            .ok_or_else(|| WorktreeError::Io("session service unavailable".into()))?
            .api
            .change_current_cwd(session_id, target.to_owned())
            .map_err(|_| WorktreeError::Io("session cwd switch failed".into()))
    }

    async fn emit_cwd_switch_if_changed(
        &self,
        session_id: &SessionId,
        previous_directory: PathBuf,
        directory: PathBuf,
    ) {
        if previous_directory == directory {
            return;
        }
        let trusted = self.host.is_directory_trusted(&directory).await;
        let payload = SessionCwdChangePayload {
            kind: CwdChangeKind::RuntimeDirectory,
            previous_directory,
            directory,
            trusted,
        };
        self.host.emit_cwd_changed(session_id, payload.clone());
        self.host.emit_cwd_changed_sync(session_id, payload).await;
    }

    fn persistent_meta(&self, session_id: &SessionId) -> Option<Arc<SessionMetaService>> {
        if self.host.sessions().is_some_and(|sessions| {
            sessions
                .api
                .is_persistence_disabled(session_id)
                .unwrap_or(false)
        }) {
            return None;
        }
        self.host.metas()
    }

    async fn persist_meta(
        &self,
        persisted: &PersistedWorktreeSession,
    ) -> Result<(), WorktreeError> {
        let Some(metas) = self.persistent_meta(&persisted.session_id) else {
            return Ok(());
        };
        let value = serde_json::to_value(StoredWorktreeRecord::from(persisted))
            .map_err(|_| WorktreeError::Io("worktree metadata serialization failed".into()))?;
        metas
            .api
            .set_session_meta(SetSessionMetaParams {
                session_id: persisted.session_id.clone(),
                plugin_name: WORKTREE_PLUGIN_NAME.to_owned(),
                name: WORKTREE_META_KEY.to_owned(),
                value: MetaValue::from(value),
                operation_id: None,
                expected_revision: None,
                expected_metadata_projection_revision: None,
            })
            .await
            .map_err(|_| WorktreeError::Io("session worktree metadata write failed".into()))?;
        Ok(())
    }

    async fn delete_meta(&self, session_id: &SessionId) {
        let Some(metas) = self.persistent_meta(session_id) else {
            return;
        };
        if metas
            .api
            .delete_session_meta_key(DeleteSessionMetaParams {
                session_id: session_id.clone(),
                plugin_name: WORKTREE_PLUGIN_NAME.to_owned(),
                name: WORKTREE_META_KEY.to_owned(),
                operation_id: None,
                expected_revision: None,
                expected_metadata_projection_revision: None,
            })
            .await
            .is_err()
        {
            agent_telemetry::event!(Warn, "session_worktree_metadata_delete_failed");
            tracing::warn!(target: LOG_TARGET, "session_worktree_metadata_delete_failed");
        }
    }

    async fn load_persisted_meta(
        &self,
        session_id: &SessionId,
    ) -> Result<Option<PersistedWorktreeSession>, WorktreeError> {
        let Some(metas) = self.persistent_meta(session_id) else {
            return Ok(None);
        };
        let Some(val) = metas
            .api
            .get_session_meta(session_id, WORKTREE_PLUGIN_NAME, WORKTREE_META_KEY)
            .await
            .map_err(|_| WorktreeError::Io("failed to read session worktree".into()))?
        else {
            return Ok(None);
        };
        let record: StoredWorktreeRecord = serde_json::from_value(val)
            .map_err(|_| WorktreeError::Io("invalid session worktree metadata".into()))?;
        // Forked sessions may inherit a copy of the parent's metadata, never its checkout.
        if record.session_id != session_id.as_str() {
            return Ok(None);
        }
        if !record.original_cwd.is_absolute() || !record.worktree_path.is_absolute() {
            return Err(WorktreeError::Io(
                "invalid session worktree directory".into(),
            ));
        }
        Ok(Some(record.into()))
    }

    pub async fn on_session_state_restored(&self, session_id: &SessionId) {
        let lock = self.session_mutex(session_id);
        let _guard = lock.lock().await;
        let persisted = match self.active_worktree(session_id).await {
            Ok(Some(stored)) => stored,
            Ok(None) => return,
            Err(_) => {
                agent_telemetry::event!(Warn, "session_worktree_restore_metadata_failed");
                tracing::warn!(target: LOG_TARGET, "session_worktree_restore_metadata_failed");
                return;
            }
        };
        let missing = matches!(persisted.worktree_path.try_exists(), Ok(false));
        let target = if missing {
            &persisted.original_cwd
        } else {
            &persisted.worktree_path
        };
        let Ok(previous) = self.switch_cwd(session_id, target) else {
            agent_telemetry::event!(Warn, "session_worktree_restore_cwd_failed");
            tracing::warn!(target: LOG_TARGET, "session_worktree_restore_cwd_failed");
            return;
        };
        if !missing {
            self.record_known_repo(persisted.original_cwd.clone());
            self.set_active(persisted.clone());
            self.emit_cwd_switch_if_changed(session_id, previous, persisted.worktree_path.clone())
                .await;
            self.host.emit_worktree_entered(
                session_id,
                SessionWorktreeEnterPayload {
                    worktree: persisted,
                    restored: true,
                },
            );
        } else {
            self.clear_active(session_id);
            self.delete_meta(session_id).await;
            self.emit_cwd_switch_if_changed(session_id, previous, persisted.original_cwd.clone())
                .await;
        }
    }

    pub async fn on_session_closed(&self, session_id: &SessionId) {
        let lock = self.session_mutex(session_id);
        let _guard = lock.lock().await;
        self.clear_active(session_id);
        // Reclaim the table entry only if no waiter could still use this lock.
        // An arriving caller acquires its Arc under the same table mutex.
        let mut locks = self
            .state
            .session_locks
            .lock()
            .expect("session_locks poisoned");
        if Arc::strong_count(&lock) == 2 {
            locks.remove(session_id);
        }
    }

    pub async fn enter_worktree(
        &self,
        session_id: &SessionId,
        name: Option<String>,
    ) -> Result<WorktreeSession, WorktreeError> {
        // 会话不存在时直接 404：工作树是会话的附属资源，不存在的 ID 不建目录、不切分支，
        // 也不在会话锁表里留一个永不回收的槽位。
        self.ensure_session_exists(session_id).await?;
        let _guard = self.begin_change(session_id).await?;
        let started = Instant::now();

        if self.active_snapshot(session_id).is_some() {
            return Err(WorktreeError::InvalidInput(
                "session already has an active worktree".to_owned(),
            ));
        }
        if let Some(existing) = self.load_persisted_meta(session_id).await? {
            if !matches!(existing.worktree_path.try_exists(), Ok(false)) {
                return Err(WorktreeError::InvalidInput(
                    "session already has an active worktree".to_owned(),
                ));
            }
            self.delete_meta(session_id).await;
        }

        let slug = match name {
            Some(ref raw) => {
                validate_input_slug(raw).map_err(|e| WorktreeError::InvalidInput(e.to_string()))?;
                raw.clone()
            }
            None => git_contracts::build_agent_worktree_slug(&Uuid::new_v4().simple().to_string()),
        };

        let original_cwd = self
            .host
            .sessions()
            .ok_or_else(|| WorktreeError::Io("session service unavailable".into()))?
            .api
            .get_cwd(session_id)
            .map_err(|_| WorktreeError::InvalidInput("session cwd unavailable".into()))?;
        validate_directory(&original_cwd)?;

        let settings_provider = self.host.settings();
        let settings: WorktreeSettings =
            load_worktree_settings(settings_provider.as_deref(), &original_cwd).await;

        // Hook branch first: if any hook handler responds, it owns creation (never silent fallback).
        let hook_req = ExecuteCodeAgentHookRequest {
            invocation_id: None,
            recheck: None,
            hook_name: "WorktreeCreate".to_owned(),
            cwd: original_cwd.clone(),
            session_id: session_id.as_str().to_owned(),
            input: json!({
                "name": slug,
                "cwd": original_cwd,
                "hook_event_name": "WorktreeCreate",
                "session_id": session_id.as_str(),
            }),
            managed: false,
            decision_only: false,
            budget: Duration::from_secs(60),
            non_interactive: false,
        };

        let mut persisted_and_used: Option<(PersistedWorktreeSession, Option<bool>)> = None;
        match self.host.dispatch_create_hook(hook_req).await {
            Ok(Some(batch)) if hook_batch_was_handled(&batch) => {
                if batch.outcome != HookOutcome::Success
                    || !batch.blocking_errors.is_empty()
                    || batch.decision == Some(HookDecision::Deny)
                {
                    let reason = batch
                        .blocking_errors
                        .first()
                        .cloned()
                        .unwrap_or_else(|| "WorktreeCreate hook denied or failed".to_owned());
                    return Err(WorktreeError::HookFailed(reason));
                }
                let wt_path_str = batch
                    .results
                    .iter()
                    .find_map(|r| r.worktree_path.as_deref())
                    .filter(|p| !p.trim().is_empty())
                    .ok_or_else(|| {
                        WorktreeError::HookFailed(
                            "WorktreeCreate hook completed without returning worktree_path"
                                .to_owned(),
                        )
                    })?;
                let worktree_path = PathBuf::from(wt_path_str);
                validate_hook_worktree_path(&original_cwd, &worktree_path)?;
                let (original_branch, original_head_commit) = if let Some(git) = self.host.git() {
                    match git.resolve_repo(&original_cwd).await {
                        Ok(Some(info)) => (
                            info.current_branch.unwrap_or_else(|| "HEAD".to_owned()),
                            info.head_commit.unwrap_or_default(),
                        ),
                        _ => ("HEAD".to_owned(), String::new()),
                    }
                } else {
                    ("HEAD".to_owned(), String::new())
                };
                persisted_and_used = Some((
                    PersistedWorktreeSession {
                        original_cwd: original_cwd.clone(),
                        worktree_path,
                        worktree_name: slug.clone(),
                        worktree_branch: git_contracts::branch_name_for_slug(&slug),
                        original_branch,
                        original_head_commit,
                        session_id: session_id.clone(),
                        tmux_session_name: None,
                        hook_based: true,
                    },
                    None,
                ));
            }
            Ok(_) => {}
            Err(err) => return Err(WorktreeError::HookFailed(err)),
        }

        let mut asset_source_root = original_cwd.clone();
        let (persisted, used_sparse_paths) = match persisted_and_used {
            Some(pair) => pair,
            None => {
                let git = self
                    .host
                    .git()
                    .ok_or_else(|| WorktreeError::Git("GitService is unavailable".to_owned()))?;
                let created = git
                    .create_worktree(CreateWorktreeRequest {
                        repo_root: original_cwd.clone(),
                        worktree_name: slug,
                        base_branch: settings.base_branch.clone(),
                        sparse_paths: settings.sparse_paths.clone(),
                        retry_on_conflict: true,
                    })
                    .await
                    .map_err(map_git_err)?;
                asset_source_root = created.repo_root.clone();
                self.record_known_repo(created.repo_root);
                (
                    PersistedWorktreeSession {
                        original_cwd,
                        worktree_path: created.worktree_path,
                        worktree_name: created.worktree_name,
                        worktree_branch: created.worktree_branch,
                        original_branch: created.original_branch,
                        original_head_commit: created.original_head_commit,
                        session_id: session_id.clone(),
                        tmux_session_name: None,
                        hook_based: false,
                    },
                    Some(created.used_sparse_paths),
                )
            }
        };

        validate_directory(&persisted.worktree_path)?;
        propagate_worktree_assets(&asset_source_root, &persisted.worktree_path, &settings)?;

        let previous = self.switch_cwd(session_id, &persisted.worktree_path)?;
        if let Err(error) = self.persist_meta(&persisted).await {
            let _ = self.switch_cwd(session_id, &previous);
            return Err(error);
        }
        self.set_active(persisted.clone());
        self.emit_cwd_switch_if_changed(session_id, previous, persisted.worktree_path.clone())
            .await;
        self.host.emit_worktree_entered(
            session_id,
            SessionWorktreeEnterPayload {
                worktree: persisted.clone(),
                restored: false,
            },
        );

        agent_telemetry::event!(Info, "session entered worktree");
        tracing::info!(target: LOG_TARGET, "session entered worktree");
        Ok(WorktreeSession {
            persisted,
            creation_duration_ms: Some(
                u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            ),
            used_sparse_paths,
        })
    }

    pub async fn exit_worktree(
        &self,
        session_id: &SessionId,
        action: WorktreeExitAction,
        discard_changes: bool,
    ) -> Result<WorktreeExitResponse, WorktreeError> {
        // 会话不存在是 404，不是「没有工作树」（410）：先判存在，再判有没有可退出的工作树。
        self.ensure_session_exists(session_id).await?;
        let _guard = self.begin_change(session_id).await?;

        let persisted = self
            .active_worktree(session_id)
            .await?
            .ok_or(WorktreeError::NoActiveWorktree)?;

        match action {
            WorktreeExitAction::Keep => {
                let previous = self.switch_cwd(session_id, &persisted.original_cwd)?;
                self.clear_active(session_id);
                self.delete_meta(session_id).await;
                self.emit_cwd_switch_if_changed(
                    session_id,
                    previous,
                    persisted.original_cwd.clone(),
                )
                .await;
                self.host.emit_worktree_exited(
                    session_id,
                    SessionWorktreeExitPayload {
                        action: WorktreeExitAction::Keep,
                        original_cwd: persisted.original_cwd.clone(),
                        worktree_path: persisted.worktree_path.clone(),
                        worktree_branch: Some(persisted.worktree_branch.clone()),
                    },
                );
                Ok(WorktreeExitResponse {
                    action: WorktreeExitAction::Keep,
                    original_cwd: persisted.original_cwd,
                    worktree_path: persisted.worktree_path,
                    worktree_branch: Some(persisted.worktree_branch),
                    tmux_session_name: persisted.tmux_session_name,
                    discarded_files: None,
                    discarded_commits: None,
                    message: "Exited worktree and preserved directory and branch.".to_owned(),
                })
            }
            WorktreeExitAction::Remove => {
                let mut discarded_files = None;
                let mut discarded_commits = None;
                let git_opt = self.host.git();

                if !discard_changes {
                    let needs_git_check = if !persisted.hook_based {
                        true
                    } else if let Some(ref git) = git_opt {
                        git.resolve_repo(&persisted.worktree_path)
                            .await
                            .ok()
                            .flatten()
                            .is_some()
                    } else {
                        false
                    };
                    if needs_git_check {
                        let git = git_opt.as_ref().ok_or(WorktreeError::WriteConflict {
                            changed_files: 0,
                            commits: 0,
                            worktree_branch: persisted.worktree_branch.clone(),
                        })?;
                        let check = git
                            .inspect_worktree(
                                &persisted.original_cwd,
                                &persisted.worktree_path,
                                Some(&persisted.original_head_commit),
                            )
                            .await
                            .map_err(|_| WorktreeError::WriteConflict {
                                changed_files: 0,
                                commits: 0,
                                worktree_branch: persisted.worktree_branch.clone(),
                            })?;
                        if !check.verifiable || check.changed_files > 0 || check.commits > 0 {
                            return Err(WorktreeError::WriteConflict {
                                changed_files: check.changed_files,
                                commits: check.commits,
                                worktree_branch: persisted.worktree_branch.clone(),
                            });
                        }
                    }
                } else if let Some(ref git) = git_opt
                    && let Ok(check) = git
                        .inspect_worktree(
                            &persisted.original_cwd,
                            &persisted.worktree_path,
                            Some(&persisted.original_head_commit),
                        )
                        .await
                {
                    discarded_files = Some(check.changed_files);
                    discarded_commits = Some(check.commits);
                }

                // Critical on Windows: switch cwd back to original workspace before removing directory.
                let previous = self.switch_cwd(session_id, &persisted.original_cwd)?;

                let remove_result: Result<(), WorktreeError> = if persisted.hook_based {
                    let remove_req = ExecuteCodeAgentHookRequest {
                        invocation_id: None,
                        recheck: None,
                        hook_name: "WorktreeRemove".to_owned(),
                        cwd: persisted.original_cwd.clone(),
                        session_id: session_id.as_str().to_owned(),
                        input: json!({
                            "worktree_path": persisted.worktree_path,
                            "name": persisted.worktree_name,
                            "cwd": persisted.original_cwd,
                            "hook_event_name": "WorktreeRemove",
                            "session_id": session_id.as_str(),
                        }),
                        managed: false,
                        decision_only: false,
                        budget: Duration::from_secs(60),
                        non_interactive: false,
                    };
                    match self.host.dispatch_remove_hook(remove_req).await {
                        Ok(Some(batch)) if hook_batch_was_handled(&batch) => {
                            let path_exists =
                                matches!(persisted.worktree_path.try_exists(), Ok(true));
                            if path_exists {
                                let msg = batch
                                    .blocking_errors
                                    .first()
                                    .cloned()
                                    .unwrap_or_else(|| {
                                        "WorktreeRemove hook completed without removing the worktree".to_owned()
                                    });
                                Err(WorktreeError::HookFailed(msg))
                            } else {
                                Ok(())
                            }
                        }
                        Ok(_) => Ok(()),
                        Err(err) => Err(WorktreeError::HookFailed(err)),
                    }
                } else {
                    match git_opt.as_ref() {
                        Some(git) => {
                            let mode = if discard_changes {
                                RemoveWorktreeMode::Force
                            } else {
                                RemoveWorktreeMode::CleanOnly
                            };
                            git.remove_worktree(RemoveWorktreeRequest {
                                repo_root: persisted.original_cwd.clone(),
                                worktree_path: persisted.worktree_path.clone(),
                                base_ref: Some(persisted.original_head_commit.clone()),
                                mode,
                                scope: RemoveWorktreeScope::ActiveEntry,
                            })
                            .await
                            .map(|_| ())
                            .map_err(map_git_err)
                        }
                        None => Err(WorktreeError::Git("GitService is unavailable".to_owned())),
                    }
                };

                if let Err(err) = remove_result {
                    // Restore the actual previous cwd on failure. A partial removal may have
                    // already deleted the checkout, in which case only the original cwd is usable.
                    if !matches!(persisted.worktree_path.try_exists(), Ok(false)) {
                        self.switch_cwd(session_id, &previous)?;
                    } else {
                        self.clear_active(session_id);
                        self.delete_meta(session_id).await;
                        self.emit_cwd_switch_if_changed(
                            session_id,
                            previous,
                            persisted.original_cwd.clone(),
                        )
                        .await;
                    }
                    return Err(err);
                }

                self.clear_active(session_id);
                self.delete_meta(session_id).await;
                self.emit_cwd_switch_if_changed(
                    session_id,
                    previous,
                    persisted.original_cwd.clone(),
                )
                .await;
                self.host.emit_worktree_exited(
                    session_id,
                    SessionWorktreeExitPayload {
                        action: WorktreeExitAction::Remove,
                        original_cwd: persisted.original_cwd.clone(),
                        worktree_path: persisted.worktree_path.clone(),
                        worktree_branch: Some(persisted.worktree_branch.clone()),
                    },
                );
                agent_telemetry::event!(Info, "session exited and removed worktree");
                tracing::info!(target: LOG_TARGET, "session exited and removed worktree");
                Ok(WorktreeExitResponse {
                    action: WorktreeExitAction::Remove,
                    original_cwd: persisted.original_cwd,
                    worktree_path: persisted.worktree_path,
                    worktree_branch: Some(persisted.worktree_branch),
                    tmux_session_name: persisted.tmux_session_name,
                    discarded_files,
                    discarded_commits,
                    message: "Exited and removed worktree.".to_owned(),
                })
            }
        }
    }

    pub async fn cleanup_stale_worktrees(&self) -> Result<(), WorktreeError> {
        self.ensure_running()?;
        let Some(git) = self.host.git() else {
            return Ok(());
        };
        let mut candidates = self
            .state
            .known_repos
            .read()
            .map(|r| r.clone())
            .unwrap_or_default();
        if let Ok(cwd) = std::env::current_dir() {
            candidates.push(cwd);
        }
        let mut roots = Vec::new();
        for candidate in candidates {
            if let Ok(Some(repo)) = git.resolve_repo(&candidate).await
                && !roots.contains(&repo.repo_root)
            {
                roots.push(repo.repo_root);
            }
        }

        let active_paths: Vec<PathBuf> = self
            .state
            .active
            .read()
            .map(|m| m.values().map(|s| s.worktree_path.clone()).collect())
            .unwrap_or_default();
        let settings_provider = self.host.settings();
        let now = SystemTime::now();

        for repo_root in roots {
            let days = read_cleanup_period_days(settings_provider.as_deref(), &repo_root).await;
            let threshold = MIN_STALE_AGE.min(Duration::from_secs(days * 86_400));
            let wt_parent = repo_root.join(".codeagent").join("worktrees");
            if !wt_parent.is_dir() {
                continue;
            }
            let Ok(entries) = std::fs::read_dir(&wt_parent) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_dir() || active_paths.iter().any(|p| p == &path) {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().into_owned();
                if !git_contracts::is_whitelisted_cleanup_slug(&name) {
                    continue;
                }
                let stale = entry
                    .metadata()
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|mtime| now.duration_since(mtime).ok())
                    .is_some_and(|age| age >= threshold);
                if stale {
                    self.ensure_running()?;
                    let _ = git
                        .remove_worktree(RemoveWorktreeRequest {
                            repo_root: repo_root.clone(),
                            worktree_path: path,
                            base_ref: None,
                            mode: RemoveWorktreeMode::CleanOnly,
                            scope: RemoveWorktreeScope::Whitelist,
                        })
                        .await;
                }
            }
        }
        Ok(())
    }

    pub fn parse_pr_reference(&self, input: &str) -> Result<Option<u32>, WorktreeError> {
        self.ensure_running()?;
        if let Some(git) = self.host.git() {
            return git
                .parse_pr_reference(input)
                .map_err(|e| WorktreeError::InvalidInput(e.to_string()));
        }
        let trimmed = input.trim();
        if let Some(digits) = trimmed.strip_prefix('#') {
            return Ok(digits.parse::<u32>().ok().filter(|n| *n > 0));
        }
        if let Ok(n) = trimmed.parse::<u32>()
            && n > 0
        {
            return Ok(Some(n));
        }
        for marker in ["/pull/", "/pulls/", "/merge_requests/"] {
            if let Some(pos) = trimmed.find(marker) {
                let num: String = trimmed[pos + marker.len()..]
                    .chars()
                    .take_while(|c| c.is_ascii_digit())
                    .collect();
                if let Ok(n) = num.parse::<u32>()
                    && n > 0
                {
                    return Ok(Some(n));
                }
            }
        }
        Ok(None)
    }

    pub async fn active_worktree(
        &self,
        session_id: &SessionId,
    ) -> Result<Option<PersistedWorktreeSession>, WorktreeError> {
        self.ensure_running()?;
        if let Some(found) = self.active_snapshot(session_id) {
            return Ok(Some(found));
        }
        self.load_persisted_meta(session_id).await
    }
}

fn validate_directory(target: &Path) -> Result<(), WorktreeError> {
    if !target.is_absolute() || !target.is_dir() {
        return Err(WorktreeError::InvalidInput(
            "session directory is unavailable".into(),
        ));
    }
    Ok(())
}

/// Reject hook-provided worktrees that can escape the requested workspace:
/// relative components are rejected before canonicalization, and a path under
/// the repo root may not traverse a symlink.
fn validate_hook_worktree_path(
    original_cwd: &Path,
    worktree_path: &Path,
) -> Result<(), WorktreeError> {
    if !worktree_path.is_absolute() || !worktree_path.is_dir() {
        return Err(WorktreeError::InvalidInput(
            "hook worktree_path must be an absolute directory".into(),
        ));
    }
    if worktree_path
        .components()
        .any(|component| matches!(component, Component::CurDir | Component::ParentDir))
    {
        return Err(WorktreeError::InvalidInput(
            "hook worktree_path must not contain . or ..".into(),
        ));
    }
    let repo_root = original_cwd.canonicalize().map_err(|error| {
        WorktreeError::Io(format!("worktree root canonicalization failed: {error}"))
    })?;
    let canonical_worktree = worktree_path.canonicalize().map_err(|error| {
        WorktreeError::Io(format!("hook worktree canonicalization failed: {error}"))
    })?;
    if !canonical_worktree.starts_with(&repo_root) {
        return Ok(());
    }
    let mut current = worktree_path;
    while current.starts_with(original_cwd) {
        let is_symlink = std::fs::symlink_metadata(current)
            .map(|metadata| metadata.is_symlink())
            .unwrap_or(false);
        if is_symlink {
            return Err(WorktreeError::InvalidInput(
                "hook worktree_path must not traverse a symlink".into(),
            ));
        }
        let Some(parent) = current.parent() else {
            break;
        };
        current = parent;
    }
    Ok(())
}

fn hook_batch_was_handled(batch: &HookBatchResult) -> bool {
    !batch.provenance.is_empty()
        || !batch.results.is_empty()
        || !batch.blocking_errors.is_empty()
        || batch.decision.is_some()
        || batch.outcome != HookOutcome::Success
}

fn map_git_err(err: GitError) -> WorktreeError {
    match err {
        GitError::InvalidSlug(msg) | GitError::UnsafePath(msg) => WorktreeError::InvalidInput(msg),
        GitError::DirtyWorktree {
            changed_files,
            commits,
        } => WorktreeError::WriteConflict {
            changed_files,
            commits,
            worktree_branch: String::new(),
        },
        GitError::Io(msg) => WorktreeError::Io(msg),
        other => WorktreeError::Git(other.to_string()),
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/session_worktree.rs"]
mod tests;

/// Cordis service adapter holding an `Arc<SessionWorktreeManager>`.
#[derive(Clone)]
pub struct SessionWorktreeHandle(pub Arc<SessionWorktreeManager>);

impl SessionWorktreeApi for SessionWorktreeHandle {
    fn create_worktree_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        name: Option<String>,
    ) -> BoxFuture<'a, Result<WorktreeSession, WorktreeError>> {
        Box::pin(async move { self.0.enter_worktree(session_id, name).await })
    }

    fn exit_worktree<'a>(
        &'a self,
        session_id: &'a SessionId,
        action: WorktreeExitAction,
        discard_changes: bool,
    ) -> BoxFuture<'a, Result<WorktreeExitResponse, WorktreeError>> {
        Box::pin(async move {
            self.0
                .exit_worktree(session_id, action, discard_changes)
                .await
        })
    }

    fn cleanup_stale_worktrees(&self) -> BoxFuture<'_, Result<(), WorktreeError>> {
        Box::pin(async move { self.0.cleanup_stale_worktrees().await })
    }

    fn parse_pr_reference(&self, input: &str) -> Result<Option<u32>, WorktreeError> {
        self.0.parse_pr_reference(input)
    }

    fn active_worktree<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<Option<PersistedWorktreeSession>, WorktreeError>> {
        Box::pin(async move { self.0.active_worktree(session_id).await })
    }
}

/// 仅作 `ctx.plugin(SessionWorktree, ())` 的插件标记；业务一律通过
/// `SessionWorktreeService` 获取，标记类型不实现 `SessionWorktreeApi`。
#[derive(Debug, Default, Clone, Copy)]
pub struct SessionWorktree;
