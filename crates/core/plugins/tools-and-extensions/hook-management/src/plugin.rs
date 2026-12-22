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
            .optional::<context_management_contracts::transcript::service::TranscriptService>()
            .optional::<context_management_contracts::context::service::ContextAttachmentsService>()
            .optional::<core_runtime_services::http_server::HttpServerService>()
            .optional::<core_runtime_services::public_events::PublicEventMappingService>()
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
        // mcp_tool / agent / prompt 三类处理器都在调用时再查找服务：MCP 可能因配置
        // 重建代次，agent-coordination 与模型运行时在登录之后才挂载，挂载期快照拿不到。
        input
            .host
            .attach_mcp_executor(mcp_contracts::hooks::McpToolHookExecutorService(
                std::sync::Arc::new(mcp::LazyMcpExecutor { ctx: ctx.clone() }),
            ));
        // agent 型：经 agent-coordination 的 Subagent::dispatch 同步运行只读子代理（Explore）。
        input.host.attach_readonly_agent(std::sync::Arc::new({
            let ctx = ctx.clone();
            move |request: hook_management_contracts::ReadonlyAgentRequest| {
                let ctx = ctx.clone();
                Box::pin(async move {
                    // 不走 inject 声明：声明 optional 会在这些服务后挂载时触发本插件
                    // 重新 apply 并退役旧引擎。lease_visible 按目录解析且保留代次 pin。
                    let coordination = ctx
                        .context()
                        .lease_visible::<subagent_contracts::SubagentService>()
                        .map_err(|_| {
                            hook_management_contracts::HookError::Unavailable(
                                "subagent dispatch".into(),
                            )
                        })?;
                    let (dispatch, caller) = agent::dispatch_for(&request);
                    let result = coordination
                        .call_async(move |coordination| async move {
                            coordination.subagent.dispatch(dispatch, caller).await
                        })
                        .await;
                    let answer = agent::outcome(result)?;
                    Ok::<_, hook_management_contracts::HookError>(gate::output(
                        &request.hook_name,
                        answer,
                    ))
                })
            }
        }));
        // prompt 型：经 LlmRuntimeService 做一次无工具文本补全。
        input.host.attach_prompt_runner(std::sync::Arc::new({
            let ctx = ctx.clone();
            move |request: hook_management_contracts::PromptRequest| {
                let ctx = ctx.clone();
                Box::pin(async move {
                    let runtime = ctx
                        .context()
                        .lease_visible::<model_access_contracts::LlmRuntimeService>()
                        .map_err(|_| {
                            hook_management_contracts::HookError::Unavailable("llm runtime".into())
                        })?;
                    let hook_name = request.hook_name.clone();
                    let completed = runtime
                        .call_async(move |runtime| async move {
                            prompt::complete(
                                runtime,
                                prompt::PromptCall {
                                    prompt: request.prompt,
                                    model: request.model,
                                },
                            )
                            .await
                        })
                        .await;
                    match completed {
                        Ok(text) => Ok::<_, hook_management_contracts::HookError>(gate::output(
                            &hook_name,
                            gate::answer(&text),
                        )),
                        Err(reason) => Err(hook_management_contracts::HookError::Execution(
                            reason.into(),
                        )),
                    }
                })
            }
        }));
        let prewarm = settings.is_some();
        let engine = HooksHandle(Arc::new(HooksEngine::new(
            input.host.clone(),
            ctx.cancellation(),
            input.report_sink.clone(),
            settings,
            ctx.get::<context_management_contracts::session::service::SessionMetaService>()
                .ok(),
            ctx.get::<context_management_contracts::transcript::service::TranscriptService>()
                .ok(),
            ctx.clone(),
        )
        .with_permission_mode(
            ctx.get::<permission_contracts::SessionPermissionModeQueryService>()
                .ok(),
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
        hook_context::register(&ctx, engine.0.hook_contexts.clone())?;
        // 传输适配器在场时登记 hook 两条通知事件的公开声明；缺席时只走进程内事件。
        if let Ok(registry) =
            ctx.service_snapshot::<core_runtime_services::public_events::PublicEventMappingService>()
        {
            public_events::register(&ctx, &registry)?;
        }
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
        let watch_registry = std::sync::Arc::new(watch::WatchRegistry::new(ctx.clone(), watch_tx));
        watch::register(
            &ctx,
            &engine,
            ctx.get::<context_management_contracts::session::service::SessionService>()
                .ok(),
            watch_registry.clone(),
            watch_rx,
        )?;
        let session_start_gate = std::sync::Arc::new(session::SessionStartGate::default());
        session::register(
            &ctx,
            &engine,
            watch_registry.clone(),
            session_start_gate.clone(),
        )?;
        session::register_session_ready(&ctx, &engine, session_start_gate.clone())?;
        bridge::register(
            &ctx,
            &engine,
            ctx.get::<context_management_contracts::session::service::SessionService>()
                .ok(),
            watch_registry.clone(),
            session_start_gate,
            ctx.get::<context_management_contracts::session::service::SessionMetaTitleService>()
                .ok(),
        )?;
        ctx.provide(std::sync::Arc::new(
            task_list_contracts::TaskHooksService::new(std::sync::Arc::new(
                tasks::TaskHookBridge {
                    engine: engine.clone(),
                },
            )),
        ))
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
        register_event::<SessionStartHook>(&ctx, engine.clone(), false)?;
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
        register_event::<WorktreeRemoveHook>(&ctx, engine.clone(), true)?;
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

mod agent;
mod bridge;
mod factory;
mod gate;
pub(crate) mod hook_context;
pub(crate) mod hook_envelope;
mod http;
mod mcp;
mod prompt;
mod public_events;
mod session;
mod tasks;
mod tool_runtime;
mod watch;
pub use factory::{Activation, Factory};
pub use http::HTTP_ROUTES;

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
                let result = event_result(&engine, request.clone()).await;
                if result.decision == Some(hook_management_contracts::HookDecision::Deny) {
                    return Ok(result);
                }
                // Pass the rewritten tool input forward through the native waterfall continuation.
                if let Some(patch) = &result.updated_input {
                    // updatedInput replaces the whole tool input object.
                    request.input["tool_input"] = patch.clone();
                }
                Ok(merge_batches(result, next.run(request).await?))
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
                agent_telemetry::event!(Warn, "hook.session_settings_preparation_failed");
                tracing::warn!("hook.session_settings_preparation_failed");
            }
            let mut result = event_result(&engine, request.clone()).await;
            retain_nonblocking_effects(&mut result);
            Ok(merge_batches(result, next.run(request).await?))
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
        agent_telemetry::event!(Warn, "hook.notification_delivery_failed");
        tracing::warn!("hook.notification_delivery_failed");
    }
}

fn merge_batches(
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
    if let Some(upstream) = result.updated_input {
        // Each updatedInput replaces the whole object; a later downstream rewrite wins.
        downstream.updated_input.get_or_insert(upstream);
    }
    if let Some(upstream) = result.updated_tool_output {
        // Output replacement is whole-artifact; a later downstream rewrite wins.
        downstream.updated_tool_output.get_or_insert(upstream);
    }
    if let Some(upstream) = result.updated_mcp_tool_output {
        downstream.updated_mcp_tool_output.get_or_insert(upstream);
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
