//! Cordis lifecycle adapter for `session-worktree`: publishes `SessionWorktreeService`,
//! registers `worktree.*` config schema, attaches session lifecycle / `ToolBeforeEvent` escape
//! guards, emits `session/cwd_change` / `session/worktree_enter` / `session/worktree_exit`,
//! and mounts `POST /api/v2/worktree/exit`.

#[path = "session_worktree_http.rs"]
mod session_worktree_http;

use crate::codeagent::session_worktree::config::register_fields;
use crate::codeagent::session_worktree::guard::evaluate_tool_before;
use crate::codeagent::session_worktree::{
    SessionWorktree, SessionWorktreeHandle, SessionWorktreeHost, SessionWorktreeManager,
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
    SessionWorktreeEnterPayload, SessionWorktreeExitPayload,
};
use cordis_plugin_sdk::{
    CallbackError, Context, DispatchMode, Event, EventRouting, InjectSpec, Listener,
    ListenerOptions, Plugin, PluginRunContext, ResourceError, Service, ServiceVisibility,
    sdk::PropertyContextExt,
};
use core_runtime_services::http_server::HttpServerService;
use git_contracts::GitService;
use hook_management_contracts::{
    ExecuteCodeAgentHookRequest, HookBatchResult, services::WorktreeCreateHook,
    services::WorktreeRemoveHook,
};
use std::convert::Infallible;
use std::path::Path;
use std::sync::Arc;
use tool_execution_contracts::{PreToolDecision, ToolBeforeEvent, ToolBeforeRequest};

const LOG_TARGET: &str = "codeagent_session_worktree";

struct CordisWorktreeHost {
    ctx: Context,
    root: Context,
}

impl SessionWorktreeHost for CordisWorktreeHost {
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

    fn metas(&self) -> Option<Arc<SessionMetaService>> {
        self.root
            .reflect()
            .get::<SessionMetaService>(ServiceVisibility::Published)
            .ok()
            .flatten()
    }

    fn settings(&self) -> Option<Arc<SettingsProvider>> {
        self.root
            .reflect()
            .get::<SettingsProvider>(ServiceVisibility::Published)
            .ok()
            .flatten()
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

    fn emit_cwd_changed(&self, payload: SessionCwdChangePayload) {
        if let Err(error) = self.ctx.emit::<SessionCwdChangeEvent>(payload) {
            tracing::warn!(
                target: LOG_TARGET,
                event = SessionCwdChangeEvent::NAME,
                error = %error,
                "session_worktree_cwd_event_emit_failed"
            );
        }
    }

    fn emit_worktree_entered(&self, payload: SessionWorktreeEnterPayload) {
        if let Err(error) = self.ctx.emit::<SessionWorktreeEnterEvent>(payload) {
            tracing::warn!(
                target: LOG_TARGET,
                event = SessionWorktreeEnterEvent::NAME,
                error = %error,
                "session_worktree_enter_event_emit_failed"
            );
        }
    }

    fn emit_worktree_exited(&self, payload: SessionWorktreeExitPayload) {
        if let Err(error) = self.ctx.emit::<SessionWorktreeExitEvent>(payload) {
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
    #[error("session worktree resource error: {0}")]
    Resource(#[from] ResourceError),
    #[error("session worktree io error: {0}")]
    Io(#[from] std::io::Error),
}

impl Plugin for SessionWorktree {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = SessionWorktreePluginError;

    fn name(&self) -> &str {
        SessionWorktreeService::NAME
    }

    fn prepare(&self, (): Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(())
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .optional::<SessionService>()
            .optional::<SessionMetaService>()
            .optional::<GitService>()
            .optional::<WorkspaceService>()
            .optional::<ConfigSchemaRegistry>()
            .optional::<SettingsProvider>()
            .optional::<HttpServerService>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        _input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        if let Ok(registry) = context.get::<ConfigSchemaRegistry>() {
            let _ = registry.call(|reg, _| register_fields(reg));
        }

        let host = Arc::new(CordisWorktreeHost {
            ctx: context.context().clone(),
            root: context.context().root(),
        });
        let manager = Arc::new(SessionWorktreeManager::new(host));

        context.on(Listener::<SessionStateRestoredEvent>::observer({
            let mgr = Arc::clone(&manager);
            move |_, payload| {
                let mgr = Arc::clone(&mgr);
                async move {
                    mgr.on_session_state_restored(&payload.session_id).await;
                    Ok(())
                }
            }
        })
        .options(ListenerOptions::global()))?;

        context.on(Listener::<SessionClosedEvent>::observer({
            let mgr = Arc::clone(&manager);
            move |_, payload| {
                let mgr = Arc::clone(&mgr);
                async move {
                    mgr.on_session_closed(&payload.session_id).await;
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
        (PreToolDecision::Ask { .. }, _) => a,
        (_, PreToolDecision::Ask { .. }) => b,
        _ => PreToolDecision::Allow,
    }
}
