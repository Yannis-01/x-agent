//! Cordis lifecycle adapter for `session-worktree`: publishes `SessionWorktreeService`,
//! registers `worktree.*` config schema, attaches session lifecycle / `ToolBeforeEvent` escape
//! guards, emits `session-management/session/cwd_change` / `session-management/session/worktree_enter` / `session-management/session/worktree_exit`,
//! and mounts `POST /api/v2/worktree/exit`.

#[path = "session_worktree_http.rs"]
mod session_worktree_http;

use super::session::SessionPlugin;
use crate::codeagent::event_envelope::envelope_for;
use crate::codeagent::event_envelope::unpack;
use crate::codeagent::session::Session;
use crate::codeagent::session_worktree::config::register_fields;
use crate::codeagent::session_worktree::guard::evaluate_tool_before;
use crate::codeagent::session_worktree::{
    SessionWorktree, SessionWorktreeHandle, SessionWorktreeHost, SessionWorktreeManager,
    SessionWorktreeState,
};
use crate::codeagent::workspace_trust::{DirectoryTrust, directory_trusted};
use codeagent_plugin_workspace_management::WorkspaceService;
use configuration_and_feature_flags_contracts::services::{ConfigSchemaRegistry, SettingsProvider};
use context_management_contracts::BoxFuture;
use context_management_contracts::session::service::session_meta_cwd::events::SessionCwdChangeEvent;
use context_management_contracts::session::service::{
    SessionClosedEvent, SessionMetaService, SessionService, SessionStateRestoredEvent,
    SessionWorktreeEnterEvent, SessionWorktreeExitEvent, SessionWorktreeService,
};
use context_management_contracts::session::session_meta_cwd::SessionCwdChangePayload;
use context_management_contracts::session::session_worktree::{
    SessionWorktreeEnterPayload, SessionWorktreeExitPayload, WorktreeError,
};
use cordis_plugin_sdk::{
    CallbackError, Context, DispatchMode, Event, EventRouting, FiberId, GenerationCancellation,
    InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, ResourceError, Service,
    ServiceLookupError, ServiceRef, ServiceVisibility, sdk::PropertyContextExt,
};
use core_contracts::SessionId;
use core_runtime_services::http_server::HttpServerService;
use git_contracts::GitService;
use hook_management_contracts::{
    ExecuteCodeAgentHookRequest, HookBatchResult, services::WorktreeCreateHook,
    services::WorktreeRemoveHook,
};
use std::collections::HashMap;
use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tool_execution_contracts::{PreToolDecision, ToolBeforeEvent, ToolBeforeRequest};

const LOG_TARGET: &str = "codeagent_session_worktree";

struct CordisWorktreeHost {
    ctx: Context,
    root: Context,
    generation: GenerationCancellation,
    worktree_cwd: Option<(ServiceRef<SessionService>, Session)>,
    settings: Option<Arc<SettingsProvider>>,
}

impl SessionWorktreeHost for CordisWorktreeHost {
    fn is_retired(&self) -> bool {
        self.generation.is_cancelled()
    }

    fn git(&self) -> Option<Arc<GitService>> {
        self.root
            .reflect()
            .get::<GitService>(ServiceVisibility::Published)
            .ok()
            .flatten()
    }

    fn sessions(&self) -> Option<Arc<SessionService>> {
        self.root
            .reflect()
            .get::<SessionService>(ServiceVisibility::Published)
            .ok()
            .flatten()
    }

    fn change_worktree_cwd(
        &self,
        session_id: &SessionId,
        target: &Path,
    ) -> Option<Result<PathBuf, WorktreeError>> {
        let (sessions, session) = self.worktree_cwd.as_ref()?;
        Some(
            sessions
                .call(|_, _| session.change_worktree_cwd(session_id, target.to_owned()))
                .map_err(|_| WorktreeError::Io("session service unavailable".into()))
                .and_then(|result| {
                    result.map_err(|_| WorktreeError::Io("session cwd switch failed".into()))
                }),
        )
    }

    fn metas(&self) -> Option<Arc<SessionMetaService>> {
        self.root
            .reflect()
            .get::<SessionMetaService>(ServiceVisibility::Published)
            .ok()
            .flatten()
    }

    fn settings(&self) -> Option<Arc<SettingsProvider>> {
        self.settings.clone()
    }

    fn is_directory_trusted<'a>(&'a self, directory: &'a Path) -> BoxFuture<'a, bool> {
        let trust = self
            .root
            .reflect()
            .get::<WorkspaceService>(ServiceVisibility::Published)
            .ok()
            .flatten()
            .map(|workspace| workspace as Arc<dyn DirectoryTrust>);
        Box::pin(async move { directory_trusted(trust.as_deref(), directory).await })
    }

    fn emit_cwd_changed(&self, session_id: &SessionId, payload: SessionCwdChangePayload) {
        if let Err(error) = self
            .ctx
            .emit::<SessionCwdChangeEvent>(envelope_for::<SessionCwdChangeEvent, _>(
                session_id, payload,
            ))
        {
            tracing::warn!(
                target: LOG_TARGET,
                event = SessionCwdChangeEvent::NAME,
                error = %error,
                "session_worktree_cwd_event_emit_failed"
            );
        }
    }

    fn emit_worktree_entered(&self, session_id: &SessionId, payload: SessionWorktreeEnterPayload) {
        if let Err(error) =
            self.ctx.emit::<SessionWorktreeEnterEvent>(
                envelope_for::<SessionWorktreeEnterEvent, _>(session_id, payload),
            )
        {
            tracing::warn!(
                target: LOG_TARGET,
                event = SessionWorktreeEnterEvent::NAME,
                error = %error,
                "session_worktree_enter_event_emit_failed"
            );
        }
    }

    fn emit_worktree_exited(&self, session_id: &SessionId, payload: SessionWorktreeExitPayload) {
        if let Err(error) = self
            .ctx
            .emit::<SessionWorktreeExitEvent>(envelope_for::<SessionWorktreeExitEvent, _>(
                session_id, payload,
            ))
        {
            tracing::warn!(
                target: LOG_TARGET,
                event = SessionWorktreeExitEvent::NAME,
                error = %error,
                "session_worktree_exit_event_emit_failed"
            );
        }
    }

    fn dispatch_create_hook<'a>(
        &'a self,
        req: ExecuteCodeAgentHookRequest,
    ) -> BoxFuture<'a, Result<Option<HookBatchResult>, String>> {
        Box::pin(async move {
            let Ok(selected) = self
                .root
                .with_event_routing(EventRouting::Broadcast)
                .events()
                .dispatch::<WorktreeCreateHook>(DispatchMode::Waterfall, req)
            else {
                return Ok(None);
            };
            match selected
                .waterfall(|_| async { Ok(HookBatchResult::default()) })
                .await
            {
                Ok(batch) => Ok(Some(batch)),
                Err(err) => Err(err.to_string()),
            }
        })
    }

    fn dispatch_remove_hook<'a>(
        &'a self,
        req: ExecuteCodeAgentHookRequest,
    ) -> BoxFuture<'a, Result<Option<HookBatchResult>, String>> {
        Box::pin(async move {
            let Ok(selected) = self
                .root
                .with_event_routing(EventRouting::Broadcast)
                .events()
                .dispatch::<WorktreeRemoveHook>(DispatchMode::Waterfall, req)
            else {
                return Ok(None);
            };
            match selected
                .waterfall(|_| async { Ok(HookBatchResult::default()) })
                .await
            {
                Ok(batch) => Ok(Some(batch)),
                Err(err) => Err(err.to_string()),
            }
        })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SessionWorktreePluginError {
    #[error("session service unavailable")]
    Lookup(#[from] ServiceLookupError),
    #[error("worktree bound to a different session instance")]
    SessionMismatch,
    #[error("session worktree has no owning fiber")]
    MissingOwner,
    #[error("session worktree resource error: {0}")]
    Resource(#[from] ResourceError),
    #[error("session worktree io error: {0}")]
    Io(#[from] std::io::Error),
}

/// Cordis reuses the prepared input when dependencies change. A cloned
/// preparation can also be installed in another runtime, with a distinct Fiber.
#[derive(Default)]
pub struct SessionWorktreeInput {
    owner: Option<SessionPlugin>,
    sessions: Mutex<HashMap<FiberId, Arc<SessionWorktreeState>>>,
}

fn register_settings(context: &PluginRunContext) -> Option<Arc<SettingsProvider>> {
    match context.get::<ConfigSchemaRegistry>() {
        Ok(registry) if matches!(registry.call(|reg, _| register_fields(reg)), Ok(Ok(()))) => {}
        Err(ServiceLookupError::Missing { .. }) => return None,
        _ => {
            // An optional settings failure must not remove the tool escape guard
            // or make an unrelated owner's configuration authoritative.
            tracing::warn!(target: LOG_TARGET, "Using default worktree settings because schema registration failed.");
            return None;
        }
    }
    context
        .get::<SettingsProvider>()
        .ok()?
        .call(|provider, _| Arc::new(provider.clone()))
        .ok()
}

impl Plugin for SessionWorktree {
    type Config = Option<SessionPlugin>;
    type Input = SessionWorktreeInput;
    type PrepareError = Infallible;
    type ApplyError = SessionWorktreePluginError;

    fn name(&self) -> &str {
        SessionWorktreeService::NAME
    }

    fn prepare(&self, owner: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(SessionWorktreeInput {
            owner,
            ..Default::default()
        })
    }

    fn inject(&self, input: &Self::Input) -> InjectSpec {
        let spec = if input.owner.is_some() {
            InjectSpec::none().require::<SessionService>()
        } else {
            InjectSpec::none().optional::<SessionService>()
        };
        spec.optional::<SessionMetaService>()
            .optional::<GitService>()
            .optional::<WorkspaceService>()
            .optional::<ConfigSchemaRegistry>()
            .optional::<SettingsProvider>()
            .optional::<HttpServerService>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let owner = context
            .context()
            .fiber()
            .ok_or(SessionWorktreePluginError::MissingOwner)?;
        let state = input
            .sessions
            .lock()
            .expect("worktree state poisoned")
            .entry(owner.id())
            .or_default()
            .clone();
        let worktree_cwd = if let Some(owner) = &input.owner {
            let sessions = context.get::<SessionService>()?;
            let session = owner
                .resolve(sessions.trace(context.context().clone()).original())
                .ok_or(SessionWorktreePluginError::SessionMismatch)?;
            Some((sessions, session))
        } else {
            None
        };
        let host = Arc::new(CordisWorktreeHost {
            ctx: context.context().clone(),
            root: context.context().root(),
            generation: context.cancellation(),
            worktree_cwd,
            settings: register_settings(&context),
        });
        let manager = Arc::new(SessionWorktreeManager::with_state(host, state));

        context.on(Listener::<SessionStateRestoredEvent>::observer({
            let mgr = Arc::clone(&manager);
            move |_, envelope| {
                let (session_id, _) = unpack(envelope);
                let mgr = Arc::clone(&mgr);
                async move {
                    mgr.on_session_state_restored(&session_id).await;
                    Ok(())
                }
            }
        })
        .options(ListenerOptions::global()))?;

        context.on(Listener::<SessionClosedEvent>::observer({
            let mgr = Arc::clone(&manager);
            move |_, envelope| {
                let (session_id, _) = unpack(envelope);
                let mgr = Arc::clone(&mgr);
                async move {
                    mgr.on_session_closed(&session_id).await;
                    Ok(())
                }
            }
        })
        .options(ListenerOptions::global()))?;

        context.on::<ToolBeforeEvent>(
            Listener::around({
                let mgr = Arc::clone(&manager);
                move |_, request: ToolBeforeRequest, next| {
                    let mgr = Arc::clone(&mgr);
                    Box::pin(async move {
                        let own = evaluate_tool_before(&mgr, &request);
                        if matches!(own, PreToolDecision::Deny { .. }) {
                            return Ok(own);
                        }
                        let downstream = next
                            .run(request)
                            .await
                            .map_err(CallbackError::with_source)?;
                        Ok(stricter_decision(own, downstream))
                    })
                }
            })
            .options(ListenerOptions::global()),
        )?;

        if let Ok(Some(http)) = context
            .context()
            .root()
            .reflect()
            .get::<HttpServerService>(ServiceVisibility::Published)
        {
            let registrar = http
                .registrar_for(&context)
                .map_err(std::io::Error::other)?;
            session_worktree_http::register(&context, &registrar, Arc::clone(&manager))?;
        }

        context.provide(Arc::new(SessionWorktreeService {
            api: Box::new(SessionWorktreeHandle(manager)),
        }))?;
        Ok(())
    }
}

fn stricter_decision(a: PreToolDecision, b: PreToolDecision) -> PreToolDecision {
    match (&a, &b) {
        (PreToolDecision::Deny { .. }, _) => a,
        (_, PreToolDecision::Deny { .. }) => b,
        (PreToolDecision::Deferred { .. }, _) => a,
        (_, PreToolDecision::Deferred { .. }) => b,
        (PreToolDecision::Ask { .. }, _) => a,
        (_, PreToolDecision::Ask { .. }) => b,
        _ => PreToolDecision::Allow,
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/plugin/codeagent/session_worktree.rs"]
mod tests;
