//! Cordis adapter for declarative hooks; no standard-event scheduling lives here.
use crate::hooks::{HooksEngine, HooksHandle};
use configuration_and_feature_flags_contracts::services::{ConfigSchemaRegistry, SettingsProvider};
use cordis_plugin_sdk::{CallbackError, InjectSpec, Listener, Plugin, PluginRunContext};
use hook_management_contracts::services::*;
use hook_management_contracts::{CodeAgentHooks, HookHost, HookRegistration};
use std::{convert::Infallible, io, sync::Arc};
#[derive(Clone)]
pub struct CodeAgentHooksConfig {
    pub host: Arc<dyn HookHost>,
    pub registrations: Vec<HookRegistration>,
    pub disable_all_hooks: bool,
    pub report_sink: Option<Arc<dyn hook_management_contracts::HookReportSink>>,
}
impl CodeAgentHooksConfig {
    /// Assemble native command/HTTP execution with existing host trust, matching and delivery ports.
    pub fn native(host: Arc<dyn HookHost>, registrations: Vec<HookRegistration>) -> Self {
        Self {
            host: Arc::new(crate::command::NativeHookHost::new(host)),
            registrations,
            disable_all_hooks: false,
            report_sink: None,
        }
    }
}
pub struct CodeAgentHooksPlugin;

pub struct ScopedCodeAgentHooksPlugin(tool_execution_contracts::ScopeKey);

impl CodeAgentHooksPlugin {
    /// Use the tool runtime's trusted scope for the input rewrite producer.
    pub fn with_tool_scope(
        scope: tool_execution_contracts::ScopeKey,
    ) -> ScopedCodeAgentHooksPlugin {
        ScopedCodeAgentHooksPlugin(scope)
    }
}

impl Plugin for ScopedCodeAgentHooksPlugin {
    type Config = CodeAgentHooksConfig;
    type Input = CodeAgentHooksConfig;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        CodeAgentHooksPlugin.name()
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        CodeAgentHooksPlugin.prepare(config)
    }

    fn inject(&self, input: &Self::Input) -> InjectSpec {
        CodeAgentHooksPlugin
            .inject(input)
            .require::<tool_execution_contracts::ToolRuntimeService>()
    }

    async fn apply(&self, ctx: PluginRunContext, input: &Self::Input) -> io::Result<()> {
        CodeAgentHooksPlugin::install(ctx, input, Some(self.0.clone())).await
    }
}

impl Plugin for CodeAgentHooksPlugin {
    type Config = CodeAgentHooksConfig;
    type Input = CodeAgentHooksConfig;
    type PrepareError = Infallible;
    type ApplyError = io::Error;
    fn name(&self) -> &str {
        "codeagent.declarative-hooks"
    }
    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }
    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .optional::<ConfigSchemaRegistry>()
            .optional::<SettingsProvider>()
            .optional::<subprocess_contracts::SubprocessExecutorService>()
            .optional::<context_management_contracts::session::service::SessionService>()
            .optional::<context_management_contracts::session::service::SessionMetaService>()
            .optional::<core_runtime_services::http_server::HttpServerService>()
    }
    async fn apply(
        &self,
        ctx: PluginRunContext,
        input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        Self::install(ctx, input, None).await
    }
}

impl CodeAgentHooksPlugin {
    async fn install(
        ctx: PluginRunContext,
        input: &CodeAgentHooksConfig,
        tool_scope: Option<tool_execution_contracts::ScopeKey>,
    ) -> io::Result<()> {
        let settings = match (
            ctx.service_snapshot::<ConfigSchemaRegistry>(),
            ctx.service_snapshot::<SettingsProvider>(),
        ) {
            (Ok(registry), Ok(provider)) => {
                crate::config::settings::register_fields(&registry).map_err(io::Error::other)?;
                Some(provider)
            }
            (
                Err(cordis_plugin_sdk::ServiceLookupError::Missing { .. }),
                Err(cordis_plugin_sdk::ServiceLookupError::Missing { .. }),
            ) => None,
            _ => {
                return Err(io::Error::other(
                    "settings registry/provider must be available together",
                ));
            }
        };
        // Command handlers never own a process themselves: the provider-owned executor is the only
        // spawn seam, so it is handed to the host before the engine can run any hook.
        if let Ok(executor) =
            ctx.service_snapshot::<subprocess_contracts::SubprocessExecutorService>()
        {
            input.host.attach_process_executor((*executor).clone());
        }
        if let Ok(executor) =
            ctx.service_snapshot::<mcp_contracts::hooks::McpToolHookExecutorService>()
        {
            input.host.attach_mcp_executor(mcp_contracts::hooks::McpToolHookExecutorService(
                executor.0.clone(),
            ));
        }
        // agent 型：经 agent-coordination 的 Subagent::dispatch 同步运行只读子代理（Explore）。
        if let Ok(coordination) =
            ctx.service_snapshot::<agent_coordination_contracts::AgentCoordinationService>()
        {
            input.host.attach_readonly_agent(std::sync::Arc::new(
                move |request: hook_management_contracts::ReadonlyAgentRequest| {
                    let coordination = coordination.clone();
                    Box::pin(async move {
                        let dispatch = agent_coordination_contracts::subagent::DispatchInput {
                            description: "hook agent".into(),
                            task_prompt: request.prompt,
                            agent_type: Some("Explore".into()),
                            run_mode: Some(agent_coordination_contracts::subagent::RunMode::Sync),
                            inherit_context: false,
                            register_name: None,
                            isolation: None,
                            model: None,
                            permission_mode: None,
                            cwd: None,
                            max_turns: None,
                            system_prompt: None,
                            tool_policy: None,
                            ephemeral: false,
                        };
                        let caller = agent_coordination_contracts::subagent::CallerContext {
                            session_id: core_contracts::SessionId::new(request.session_id),
                            agent_id: core_contracts::AgentId::new("hook-agent"),
                            agent_type: None,
                        };
                        let value = match coordination.subagent.dispatch(dispatch, caller).await {
                            Ok(agent_coordination_contracts::subagent::DispatchResult::Sync(
                                result,
                            )) => serde_json::json!({
                                "ok": true,
                                "content": result.content,
                                "tool_calls": result.tool_calls,
                            }),
                            Ok(_) => serde_json::json!({ "ok": true }),
                            Err(error) => serde_json::json!({
                                "ok": false,
                                "reason": error.to_string(),
                            }),
                        };
                        Ok::<_, hook_management_contracts::HookError>(value)
                    })
                },
            ));
        }
        // prompt 型：经 LlmRuntimeService 做一次无工具文本补全。
        if let Ok(runtime) = ctx.service_snapshot::<model_access_contracts::LlmRuntimeService>() {
            input.host.attach_prompt_runner(std::sync::Arc::new(
                move |request: hook_management_contracts::PromptRequest| {
                    let runtime = runtime.clone();
                    Box::pin(async move {
                        let value = match prompt::complete(
                            runtime,
                            prompt::PromptCall {
                                prompt: request.prompt,
                                model: request.model,
                            },
                        )
                        .await
                        {
                            Ok(text) => serde_json::json!({ "ok": true, "content": text }),
                            Err(reason) => serde_json::json!({
                                "ok": false,
                                "reason": reason,
                            }),
                        };
                        Ok::<_, hook_management_contracts::HookError>(value)
                    })
                },
            ));
        }
        let prewarm = settings.is_some();
        let engine = HooksHandle(Arc::new(HooksEngine::new(
            input.host.clone(),
            ctx.cancellation(),
            input.report_sink.clone(),
            settings,
            ctx.get::<context_management_contracts::session::service::SessionMetaService>()
                .ok(),
            ctx.clone(),
        )));
        engine
            .set_disabled(input.disable_all_hooks)
            .map_err(io::Error::other)?;
        engine
            .replace(input.registrations.clone())
            .map_err(io::Error::other)?;
        // The process directory is the only cwd available before a session exists; sessions and
        // settings changes prewarm their own.
        if prewarm && let Ok(cwd) = std::env::current_dir() {
            engine.0.spawn_prewarm(vec![cwd]);
        }
        let owned = engine.clone();
        ctx.defer("codeagent.hooks.cleanup", move || async move {
            owned.0.shutdown().await;
            Ok::<_, io::Error>(())
        })
        .map_err(io::Error::other)?;
        ctx.provide(Arc::new(CodeAgentHooksService(Arc::new(engine.clone()))))
            .map_err(io::Error::other)?;
        ctx.provide(Arc::new(HookNotificationsService(
            engine.0.notifications.clone(),
        )))
        .map_err(io::Error::other)?;
        if let Ok(http_server) =
            ctx.service_snapshot::<core_runtime_services::http_server::HttpServerService>()
        {
            let hooks = ctx
                .service_snapshot::<CodeAgentHooksService>()
                .map_err(io::Error::other)?;
            let registrar = http_server.registrar_for(&ctx).map_err(io::Error::other)?;
            http::register(&ctx, &registrar, hooks)?;
        }
        tool_runtime::register(&ctx, &engine, tool_scope).await?;
        let (watch_tx, watch_rx) = tokio::sync::mpsc::unbounded_channel();
        let watch_registry = std::sync::Arc::new(watch::WatchRegistry::new(
            ctx.get::<fs_contracts::services::file_system::FileSystemService>().ok(),
            watch_tx,
        ));
        watch::register(
            &ctx,
            &engine,
            ctx.get::<context_management_contracts::session::service::SessionService>().ok(),
            watch_registry.clone(),
            watch_rx,
        )?;
        session::register(&ctx, &engine, watch_registry.clone())?;
        bridge::register(
            &ctx,
            &engine,
            ctx.get::<context_management_contracts::session::service::SessionService>().ok(),
            watch_registry.clone(),
        )?;
        ctx.provide(std::sync::Arc::new(task_list_contracts::TaskHooksService::new(
            std::sync::Arc::new(tasks::TaskHookBridge { engine: engine.clone() }),
        )))
        .map_err(io::Error::other)?;
        register_event::<PreToolUseHook>(&ctx, engine.clone(), true)?;
        register_effects::<PostToolUseHook>(&ctx, engine.clone())?;
        register_effects::<PostToolUseFailureHook>(&ctx, engine.clone())?;
        // STUB(The Agent Runtime phase waterfall does not expose the actual
        // submitted prompt or the model request that consumes Hook context.)
        register_effects::<UserPromptSubmitHook>(&ctx, engine.clone())?;
        // STUB(The Agent Runtime continuation waterfall runs for error retries.
        // Stop needs a native decision point before successful termination.)
        register_event::<StopHook>(&ctx, engine.clone(), true)?;
        register_event::<StopFailureHook>(&ctx, engine.clone(), false)?;
        register_effects::<SubagentStartHook>(&ctx, engine.clone())?;
        register_event::<SubagentStopHook>(&ctx, engine.clone(), true)?;
        register_event::<TaskCreatedHook>(&ctx, engine.clone(), false)?;
        register_event::<TaskCompletedHook>(&ctx, engine.clone(), false)?;
        register_event::<TeammateIdleHook>(&ctx, engine.clone(), false)?;
        register_event::<SessionStartHook>(&ctx, engine.clone(), true)?;
        register_event::<SessionEndHook>(&ctx, engine.clone(), false)?;
        register_effects::<PreCompactHook>(&ctx, engine.clone())?;
        register_effects::<PostCompactHook>(&ctx, engine.clone())?;
        register_event::<NotificationHook>(&ctx, engine.clone(), false)?;
        register_event::<PermissionRequestHook>(&ctx, engine.clone(), true)?;
        register_event::<PermissionDeniedHook>(&ctx, engine.clone(), false)?;
        register_effects::<SetupHook>(&ctx, engine.clone())?;
        register_effects::<InstructionsLoadedHook>(&ctx, engine.clone())?;
        register_effects::<CwdChangedHook>(&ctx, engine.clone())?;
        register_effects::<FileChangedHook>(&ctx, engine.clone())?;
        register_event::<WorktreeCreateHook>(&ctx, engine.clone(), true)?;
        register_event::<WorktreeRemoveHook>(&ctx, engine.clone(), false)?;
        register_effects::<ElicitationHook>(&ctx, engine.clone())?;
        register_event::<ElicitationResultHook>(&ctx, engine.clone(), false)?;
        register_event::<ConfigChangeHook>(&ctx, engine.clone(), false)?;
        register_effects::<MessageDisplayHook>(&ctx, engine.clone())?;
        ctx.on::<ExecuteCodeAgentHook>(Listener::around(move |_, request, _next| {
            let engine = engine.clone();
            Box::pin(async move {
                engine
                    .execute(request)
                    .await
                    .map_err(|e| CallbackError::new(e.to_string()))
            })
        }))
        .map_err(io::Error::other)?;
        Ok(())
    }
}

mod factory;
mod http;
mod session;
mod tool_runtime;
mod bridge;
mod watch;
mod tasks;
mod prompt;
pub use factory::{Activation, Factory};

fn register_event<E>(ctx: &PluginRunContext, engine: HooksHandle, intercept: bool) -> io::Result<()>
where
    E: cordis_plugin_sdk::Event<
            Args = hook_management_contracts::ExecuteCodeAgentHookRequest,
            Output = hook_management_contracts::HookBatchResult,
        >,
{
    if intercept {
        ctx.on::<E>(Listener::<E>::around(move |_, mut request, next| {
            let engine = engine.clone();
            Box::pin(async move {
                request.hook_name = E::NAME.into();
                if request.input.is_object() {
                    request.input["hook_event_name"] = E::NAME.into();
                    request.input["session_id"] = request.session_id.clone().into();
                    request.input["process_id"] = request.session_id.clone().into();
                    request.input["cwd"] = request.cwd.to_string_lossy().to_string().into();
                }
                let original_input = request.input["tool_input"].clone();
                let result = event_result(&engine, request.clone()).await;
                if result.decision == Some(hook_management_contracts::HookDecision::Deny) {
                    return Ok(result);
                }
                // Pass the rewritten tool input forward through the native waterfall continuation.
                if let Some(patch) = &result.updated_input {
                    if !request.input["tool_input"].is_object() {
                        request.input["tool_input"] = serde_json::json!({});
                    }
                    crate::merge::merge_input(
                        &mut request.input["tool_input"],
                        patch,
                        &mut Vec::new(),
                    );
                }
                Ok(merge_batches(
                    &original_input,
                    result,
                    next.run(request).await?,
                ))
            })
        }))
        .map_err(io::Error::other)?;
    } else {
        ctx.on::<E>(Listener::<E>::observer(move |_, mut request| {
            let engine = engine.clone();
            async move {
                request.hook_name = E::NAME.into();
                notify(&engine, request).await;
                Ok(())
            }
        }))
        .map_err(io::Error::other)?;
    }
    Ok(())
}

fn register_effects<E>(ctx: &PluginRunContext, engine: HooksHandle) -> io::Result<()>
where
    E: cordis_plugin_sdk::Event<
            Args = hook_management_contracts::ExecuteCodeAgentHookRequest,
            Output = hook_management_contracts::HookBatchResult,
        >,
{
    ctx.on::<E>(Listener::<E>::around(move |_, mut request, next| {
        let engine = engine.clone();
        Box::pin(async move {
            request.hook_name = E::NAME.into();
            // Bind the new cwd before running hooks configured for that directory.
            if E::NAME == "CwdChanged"
                && !request.session_id.is_empty()
                && engine
                    .0
                    .prepare_settings(Some(&request.session_id), &request.cwd, false)
                    .await
                    .is_err()
            {
                tracing::warn!("hook.session_settings_preparation_failed");
            }
            let original_input = request.input["tool_input"].clone();
            let mut result = event_result(&engine, request.clone()).await;
            retain_nonblocking_effects(&mut result);
            Ok(merge_batches(
                &original_input,
                result,
                next.run(request).await?,
            ))
        })
    }))
    .map(|_| ())
    .map_err(io::Error::other)
}

fn retain_nonblocking_effects(batch: &mut hook_management_contracts::HookBatchResult) {
    use hook_management_contracts::HookOutcome;
    batch.decision = None;
    batch.updated_input = None;
    batch.blocking_errors.clear();
    if batch.outcome == HookOutcome::Blocked {
        batch.outcome = HookOutcome::Success;
    }
}

async fn notify(
    engine: &HooksHandle,
    request: hook_management_contracts::ExecuteCodeAgentHookRequest,
) {
    let result = event_result(engine, request.clone()).await;
    if engine
        .0
        .deliver_notification(&request, result)
        .await
        .is_err()
    {
        tracing::warn!("hook.notification_delivery_failed");
    }
}

fn merge_batches(
    original_input: &serde_json::Value,
    result: hook_management_contracts::HookBatchResult,
    mut downstream: hook_management_contracts::HookBatchResult,
) -> hook_management_contracts::HookBatchResult {
    downstream.generation = result.generation;
    let mut contexts = result.additional_contexts;
    contexts.append(&mut downstream.additional_contexts);
    downstream.additional_contexts = contexts;
    downstream.blocking_errors.extend(result.blocking_errors);
    downstream.provenance.extend(result.provenance);
    use hook_management_contracts::HookOutcome;
    downstream.outcome = match (result.outcome, downstream.outcome) {
        (HookOutcome::Blocked, _) | (_, HookOutcome::Blocked) => HookOutcome::Blocked,
        (HookOutcome::Failed, _) | (_, HookOutcome::Failed) => HookOutcome::Failed,
        _ => HookOutcome::Success,
    };
    downstream.results.extend(result.results);
    downstream.diagnostics.extend(result.diagnostics);
    downstream.decision = downstream.decision.max(result.decision);
    downstream.stop_loop |= result.stop_loop;
    if let Some(mut upstream) = result.updated_input {
        if let Some(patch) = downstream.updated_input.take() {
            crate::merge::compose_input(
                original_input,
                &mut upstream,
                &patch,
                &mut downstream.diagnostics,
            );
        }
        downstream.updated_input = Some(upstream);
    }
    if matches!(
        downstream.decision,
        Some(
            hook_management_contracts::HookDecision::Deny
                | hook_management_contracts::HookDecision::Defer
        )
    ) {
        downstream.updated_input = None;
    }
    downstream
}

// Infrastructure failures are diagnostics, never a broken standard event chain or implicit deny.
async fn event_result(
    engine: &HooksHandle,
    request: hook_management_contracts::ExecuteCodeAgentHookRequest,
) -> hook_management_contracts::HookBatchResult {
    engine.execute(request).await.unwrap_or_else(|error| {
        hook_management_contracts::HookBatchResult {
            outcome: hook_management_contracts::HookOutcome::Failed,
            diagnostics: vec![
                match error {
                    hook_management_contracts::HookError::Unavailable(_) => "dependency_missing",
                    _ => "hook.execution_failed",
                }
                .into(),
            ],
            ..Default::default()
        }
    })
}
