//! Ask 插件装配入口：组装业务组件，并向 Cordis 声明服务、回调和定时维护。
use crate::contracts::permission_approval::*;
use crate::contracts::services::permission_approval::{
    CordisGetPermissionApprovalHandler, PermissionApprovalService, provide_effect,
};
use crate::permission_approval::{
    ApprovalConfig, MemoryStoreFactory, PermissionApproval,
    effects::{self, MakeSignal},
    process_permission_approval::{ExtendAsk, ExtendAskInput, PrepareEffect, PreparedEffect},
};
use cordis_plugin_sdk::{
    CallbackError, Context, DispatchMode, Event, EventRouting, GenerationCancellation, InjectSpec,
    Listener, ListenerOptions, Plugin, PluginRunContext,
};
use core_runtime_services::http_server::HttpServerService;
use permission_contracts::PermissionRequestWillAsk;
use std::{future::Future, pin::Pin, sync::Arc, time::Duration};
use tool_execution_contracts::services::tool_runtime::{ToolAskEvent, ToolAskRequest};

// 私有内部事件：处理已接受的 Always 效果，不是外部创建 Ask 的入口。
// 外部创建/回复请求使用下方发布的 PermissionApprovalService。
struct ProcessEffect;
impl Event for ProcessEffect {
    const NAME: &'static str = "codeagent.approval.process_effect";
    type Args = String;
    type Output = ();
}
fn ask_state_name(state: AskState) -> &'static str {
    match state {
        AskState::Pending => "pending",
        AskState::Approved => "approved",
        AskState::Rejected => "rejected",
        AskState::Cancelled => "cancelled",
        AskState::Expired => "expired",
    }
}

fn reply_name(reply: Option<ReplyChoice>) -> &'static str {
    match reply {
        None => "none",
        Some(ReplyChoice::Once) => "once",
        Some(ReplyChoice::Always) => "always",
        Some(ReplyChoice::Reject) => "reject",
    }
}

fn effect_state_name(state: &AlwaysEffectState) -> &'static str {
    match state {
        AlwaysEffectState::NotRequested => "not_requested",
        AlwaysEffectState::Pending => "pending",
        AlwaysEffectState::Applied { .. } => "applied",
        AlwaysEffectState::NotApplied { .. } => "not_applied",
        AlwaysEffectState::OutcomeUnknown { .. } => "outcome_unknown",
    }
}

/// 一条已提交的审批事实：记录它的标识、状态和回复，供定位一次审批的来龙去脉。
fn log_approval_fact(event: &ApprovalEvent) {
    let (name, view): (&'static str, &AskRequestView) = match event {
        ApprovalEvent::Asked(view) => ("approval_asked", view),
        ApprovalEvent::Resolved(view) => ("approval_resolved", view),
        ApprovalEvent::EffectResolved(view) => ("approval_effect_resolved", view),
    };
    agent_telemetry::event!(
        Info,
        "approval_fact",
        approval_id = &view.id,
        optional_session_id = view.scope.session.as_deref(),
        call_id = view.correlation.operation_id.as_str(),
    );
    tracing::info!(
        target: crate::LOG_TARGET,
        event = name,
        request_id = %view.id,
        session_id = view.scope.session.as_deref(),
        call_id = crate::diagnostic_id(view.correlation.operation_id.as_str()),
        state = ask_state_name(view.state),
        reply = reply_name(view.effective_reply),
        downgraded = view.was_downgraded,
        effect_state = effect_state_name(&view.effect_state),
        "approval_fact"
    );
}

// 发布一条带统一外层的权限通知事件；派发失败和监听器失败各记一条错误。
fn emit<E: cordis_plugin_sdk::Event<Args = T, Output = ()>, T: Clone>(
    context: &Context,
    payload: T,
) {
    let dispatch = match context.dispatch::<E>(EventRouting::Broadcast, payload, DispatchMode::Emit)
    {
        Ok(dispatch) => dispatch,
        Err(_) => {
            agent_telemetry::event!(Error, "approval_event_publish_failed");
            tracing::error!(
                target: crate::LOG_TARGET,
                event = E::NAME,
                "error.type" = "dispatch_rejected",
                "approval_event_publish_failed"
            );
            return;
        }
    };
    if let Err(_) = dispatch.emit_contained(|_| {}) {
        agent_telemetry::event!(Error, "approval_event_publish_failed");
        tracing::error!(
            target: crate::LOG_TARGET,
            event = E::NAME,
            "error.type" = "listener_failed",
            "approval_event_publish_failed"
        );
    }
}
struct CordisSink(Context);
/// 扩展步骤：派发 waterfall，让其他插件补充随通知事件发出的扩展数据；监听器失败时按没有扩展数据继续。
fn extend_ask(context: Context) -> ExtendAsk {
    Arc::new(move |input: ExtendAskInput| {
        let context = context.clone();
        Box::pin(async move {
            let args = permission_contracts::PermissionAskExtrasArgs {
                subject: input.subject,
                workspace: input.workspace,
                session: input.session,
                call_id: input.call_id,
                tool_name: input.tool_name,
                extras: Default::default(),
            };
            // 没有监听器时不进入 waterfall：派发没有意义，还会在调用方等待结果时多一次让出。
            let has_listener = matches!(
                context.dispatch::<PermissionRequestWillAsk>(
                    EventRouting::Broadcast,
                    args.clone(),
                    DispatchMode::Waterfall,
                ),
                Ok(dispatch) if !dispatch.is_empty()
            );
            if !has_listener {
                return Default::default();
            }
            match context
                .waterfall::<PermissionRequestWillAsk, _, _>(args, |args| async move {
                    Ok::<_, CallbackError>(args)
                })
                .await
            {
                Ok(result) => result.extras,
                Err(_) => {
                    agent_telemetry::event!(Warn, "approval_ask_extras_unavailable");
                    tracing::warn!(
                        target: crate::LOG_TARGET,
                        event = PermissionRequestWillAsk::NAME,
                        "error.type" = "listener_failed",
                        "approval_ask_extras_unavailable"
                    );
                    Default::default()
                }
            }
        })
    })
}

impl ApprovalEventSink for CordisSink {
    fn publish(&self, event: ApprovalEvent) {
        log_approval_fact(&event);
        // 审批事实在这里转换成带统一外层的权限通知事件并发出。
        use crate::permission_approval::PermissionEvent;
        use permission_contracts::events::{
            PermissionRequestAsked, PermissionRequestEffectResolved, PermissionRequestResolved,
            PermissionRequestTimedOut,
        };
        // 消息归属查询按发布可见性做一次性查找；会话服务缺席时保持缺失。
        let context = &self.0;
        let message_for_call = |session_id: &str, call_id: &str| {
            super::message_attribution::message_for_tool_call(context, session_id, call_id)
        };
        for permission_event in
            crate::permission_approval::publish_permission_events::permission_events_for(
                &event,
                &message_for_call,
            )
        {
            match permission_event {
                PermissionEvent::Asked(event) => emit::<PermissionRequestAsked, _>(&self.0, event),
                PermissionEvent::TimedOut(event) => {
                    emit::<PermissionRequestTimedOut, _>(&self.0, event)
                }
                PermissionEvent::Resolved(event) => {
                    emit::<PermissionRequestResolved, _>(&self.0, event)
                }
                PermissionEvent::EffectResolved(event) => {
                    emit::<PermissionRequestEffectResolved, _>(&self.0, event)
                }
            }
        }
    }
}
struct Cancellation(GenerationCancellation);
impl EffectCancellation for Cancellation {
    fn is_cancelled(&self) -> bool {
        self.0.is_cancelled()
    }
    fn cancelled(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(self.0.cancelled())
    }
}
struct DeadlineSignal {
    base: GenerationCancellation,
    clock: Arc<dyn ApprovalClock>,
    deadline: u64,
}
impl EffectCancellation for DeadlineSignal {
    fn is_cancelled(&self) -> bool {
        self.base.is_cancelled() || self.clock.monotonic_ms() >= self.deadline
    }
    fn cancelled(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async move {
            loop {
                if self.is_cancelled() {
                    return;
                }
                let remaining = self
                    .deadline
                    .saturating_sub(self.clock.monotonic_ms())
                    .min(100);
                tokio::select! {
                    _=self.base.cancelled()=>return,
                    _=tokio::time::sleep(Duration::from_millis(remaining.max(1)))=>{}
                }
            }
        })
    }
}

/// 可独立挂载的审批插件，默认使用内存存储。
pub struct PermissionApprovalPlugin;
impl Plugin for PermissionApprovalPlugin {
    type Config = ApprovalConfig;
    type Input = ApprovalConfig;
    type PrepareError = ApprovalError;
    type ApplyError = std::io::Error;
    fn name(&self) -> &str {
        "codeagent.approval"
    }
    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        config.limits.validate()?;
        if config.tick_interval.is_zero() {
            return Err(ApprovalError::InvalidRequest(
                "maintenance interval must be positive".into(),
            ));
        }
        Ok(config)
    }
    /// 配置模块是可选依赖：挂载了就从它读取审批超时，没挂载就永不超时。
    /// 权限插件的会话权限服务、规则编辑服务和额外工作目录服务也是可选依赖：声明后，插件启动时它们
    /// 如果已挂载就一定能取到；前两个供“始终允许”的授权处理器使用，第三个供 SDK 的工作目录接口使用。
    /// HTTP 服务也是可选依赖：挂载时登记 SDK 权限接口，缺席时只发布服务。
    /// 模型服务不声明为依赖：声明会让插件在模型服务发布后无故重启，内存里的待审批请求随之丢失。
    /// 风险解释由独立的解释组件提供，它自己声明模型依赖。
    fn inject(&self, _: &Self::Input) -> InjectSpec {
        use configuration_and_feature_flags_contracts::services::{
            ConfigSchemaRegistry, SettingsProvider, SettingsWriter,
        };
        InjectSpec::none()
            .optional::<SettingsProvider>()
            .optional::<ConfigSchemaRegistry>()
            .optional::<SettingsWriter>()
            .optional::<codeagent_plugin_permission::contracts::services::permission::SessionPermissionModeService>()
            .optional::<codeagent_plugin_permission::contracts::services::permission_rules::EditPermissionRulesService>()
            .optional::<codeagent_plugin_permission::contracts::services::permission::AdditionalDirectoriesService>()
            .optional::<HttpServerService>()
            .optional::<core_runtime_services::public_events::PublicEventMappingService>()
            // 会话服务：审批以会话为单位，请求记录所属会话的工作目录，供 permission.list 按目录过滤。
            // 按必选依赖声明：它缺席时本插件不激活，端点不会带着空目录带病上线。
            .require::<context_management_contracts::session::service::session::SessionService>()
    }
    async fn apply(
        &self,
        ctx: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        // 1. 选择可替换存储和状态通知出口，默认使用内存及 Cordis 事件。
        // 配置模块已挂载时，通过它读取审批超时配置。
        let mut config = config.clone();
        if let Ok(registry) = ctx
            .service_snapshot::<configuration_and_feature_flags_contracts::services::ConfigSchemaRegistry>()
        {
            // 登记审批模块用到的配置项；没登记的配置项不会出现在读取结果里。
            if let Err(_) = registry.register_fields(
                codeagent_plugin_permission::permission_evaluate::read_permission_settings::permission_field_registration(),
            ) {
                agent_telemetry::event!(Error, "approval_config_fields_registration_failed");
                tracing::error!(
                    target: crate::LOG_TARGET,
                    "approval_config_fields_registration_failed"
                );
            }
        }
        if config.settings_reader.is_none()
            && let Ok(provider) = ctx
                .service_snapshot::<configuration_and_feature_flags_contracts::services::SettingsProvider>()
        {
            config.settings_reader = Some(Arc::new(
                codeagent_plugin_permission::permission_evaluate::read_permission_settings::SettingsPermissionReader::new(
                    (*provider).clone(),
                ),
            ));
        }
        let config = &config;
        // 传输适配器在场时登记审批事件的公开投影；适配器缺席不影响审批服务本身。
        if let Ok(registry) = ctx
            .service_snapshot::<core_runtime_services::public_events::PublicEventMappingService>()
        {
            super::public_events::register(&ctx, &registry)?;
        }
        // 配置里的默认超时：启动时读取 permissionWaitTimeoutMs，配置变更后重新读取。
        // 单独设置的默认超时优先于配置；配置里也没有时永不超时。
        let settings_timeout = crate::permission_approval::config::settings_timeout();
        let load_timeout = {
            let settings_timeout = settings_timeout.clone();
            let reader = config.settings_reader.clone();
            Arc::new(move || {
                let settings_timeout = settings_timeout.clone();
                let reader = reader.clone();
                async move {
                    let Some(reader) = reader else {
                        return None;
                    };
                    let timeout = reader
                        .read_permission_settings(None)
                        .await
                        .ok()
                        .and_then(|settings| settings.permission_wait_timeout);
                    if let Ok(mut value) = settings_timeout.write() {
                        *value = timeout;
                    }
                    timeout
                }
            })
        };
        let factory = config.store_factory.clone().unwrap_or_else(|| {
            Arc::new(
                MemoryStoreFactory::new(config.limits.clone(), config.clock.clone())
                    .with_settings_timeout(settings_timeout.clone()),
            )
        });
        let store = factory.open().await.map_err(std::io::Error::other)?;
        let events = config
            .events
            .clone()
            .unwrap_or_else(|| Arc::new(CordisSink(ctx.context().clone())));
        let context = ctx.context().clone();
        let prepare: PrepareEffect = Arc::new(move |id| {
            let dispatch = context
                .dispatch::<ProcessEffect>(EventRouting::Broadcast, id, DispatchMode::Emit)
                .map_err(|_| ApprovalError::Unavailable)?;
            if dispatch.is_empty() {
                return Err(ApprovalError::Unavailable);
            }
            Ok(Box::new(move || {
                dispatch
                    .emit_contained(|_| {})
                    .map_err(|_| ApprovalError::Unavailable)
            }) as PreparedEffect)
        });
        // 2. 把存储、效果目录、时钟等组合成业务协调器。
        let coordinator = PermissionApproval::new(
            config,
            store,
            Arc::new(CordisGetPermissionApprovalHandler(ctx.context().clone())),
            events,
            prepare,
            extend_ask(ctx.context().clone()),
            Arc::new(Cancellation(ctx.cancellation())),
        )
        .with_settings_timeout(settings_timeout.clone());
        let permission_approval = Arc::new(coordinator);
        // 启动时读取一次配置里的默认超时。
        load_timeout().await;
        // 配置变更后重新读取默认超时；只影响之后创建的审批请求。
        {
            let load_timeout = load_timeout.clone();
            ctx.on::<configuration_and_feature_flags_contracts::services::ConfigChanged>(
                Listener::observer(move |_, change: configuration_and_feature_flags_contracts::services::SettingsChange| {
                    let load_timeout = load_timeout.clone();
                    let _ = &change;
                    async move {
                        load_timeout().await;
                        Ok::<(), CallbackError>(())
                    }
                })
                .options(ListenerOptions::global()),
            )
            .map_err(std::io::Error::other)?;
        }
        let current = permission_approval.clone();
        let cancellation = ctx.cancellation();
        let clock = permission_approval.clock.clone();
        let signal: MakeSignal = Arc::new(move |deadline| {
            Arc::new(DeadlineSignal {
                base: cancellation.clone(),
                clock: clock.clone(),
                deadline,
            })
        });
        // 3. 声明长期效果的业务回调；调用和异步任务生命周期由 Cordis 管理。
        ctx.on::<ProcessEffect>(
            Listener::observer(move |_, id| {
                let (current, signal) = (current.clone(), signal.clone());
                async move {
                    effects::process(&current, id, signal)
                        .await
                        .map_err(CallbackError::with_source)
                }
            })
            .options(ListenerOptions::global()),
        )
        .map_err(std::io::Error::other)?;
        // 4. 定时处理到期、回收和未开始的效果，不自建后台任务管理器。
        let maintenance = permission_approval.clone();
        // 新版 Cordis 的 Timer 需要额外的 feature，插件统一用受管任务配合 tokio 的定时器。
        let tick = config.tick_interval;
        ctx.spawn_task(async move {
            let mut ticker = tokio::time::interval(tick);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                ticker.tick().await;
                if let Err(_) = maintenance.maintenance().await {
                    agent_telemetry::event!(Error, "approval_maintenance_failed");
                    tracing::error!(
                        target: crate::LOG_TARGET,
                        "approval_maintenance_failed"
                    );
                }
            }
        })
        .map_err(std::io::Error::other)?;
        // 5. 发布公开服务：create_permission_ask / reply / wait_permission_approval 等从这里进入。
        let approval_service =
            Arc::new(PermissionApprovalService::new(permission_approval.clone()));
        ctx.provide(approval_service.clone())
            .map_err(std::io::Error::other)?;
        // SDK 权限接口随当前代次登记；HTTP 服务缺席时只发布服务，登记失败则阻止激活。
        if let Ok(http) = ctx.service_snapshot::<HttpServerService>() {
            let registrar = http.registrar_for(&ctx).map_err(std::io::Error::other)?;
            crate::http::register(
                &ctx,
                &registrar,
                approval_service.clone(),
                ctx.context().clone(),
                config.kernel_bridge.clone(),
            )?;
        }
        // 同一后端再发布一个只读的待审批计数入口，供运行时判断等待是否全部结束。
        let pending_asks: Arc<dyn permission_contracts::CountPendingPermissionAsks> =
            approval_service;
        ctx.provide(Arc::new(
            permission_contracts::PendingPermissionAsksService::new(pending_asks),
        ))
        .map_err(std::io::Error::other)?;
        // 6. 注册“始终允许”的两种授权处理器；切换模式需要会话权限服务，写入规则需要规则编辑服务。
        if config.register_builtin_effects {
            if let Ok(sessions) =
                ctx.context()
                    .get::<codeagent_plugin_permission::contracts::services::permission::SessionPermissionModeService>()
            {
                provide_effect(
                    &ctx,
                    Arc::new(
                        crate::permission_approval_effects::SessionModeGrantEffect::new(sessions),
                    ) as Arc<dyn ApprovalEffectHandler>,
                )
                .map_err(std::io::Error::other)?;
            }
            provide_effect(
                &ctx,
                Arc::new(
                    crate::permission_approval_effects::SettingsRuleGrantEffect::new(
                        ctx.service_snapshot::<codeagent_plugin_permission::contracts::services::permission_rules::EditPermissionRulesService>()
                            .is_ok()
                            .then(|| ctx.context().clone()),
                    ),
                ) as Arc<dyn ApprovalEffectHandler>,
            )
            .map_err(std::io::Error::other)?;
        }
        // 监听工具运行时的 tool.execute.ask：权限判断要求询问用户时，工具运行时发起这个事件，
        // 这里创建审批请求并等待用户回复，再把结果告诉工具运行时。
        ctx
            .service_snapshot::<context_management_contracts::session::service::session::SessionService>()
            .map_err(std::io::Error::other)?;
        let directories = Some(Arc::new(
            codeagent_plugin_permission::permission_evaluate::session_permission_adapters::SessionServiceDirectoryReader::new(
                ctx.context().clone(),
            ),
        ) as Arc<dyn codeagent_plugin_permission::permission_evaluate::config::ReadSessionDirectory>);
        let handler = Arc::new(crate::permission_approval::HandleToolExecuteAsk::new(
            permission_approval.clone(),
            directories,
        ));
        let interactive = config.interactive;
        let feedback_context = ctx.context().clone();
        ctx.on::<ToolAskEvent>(
            Listener::around(move |_, request: ToolAskRequest, next| {
                let handler = handler.clone();
                let feedback_context = feedback_context.clone();
                Box::pin(async move {
                    // Only unresolved Ask reaches this listener. No private client can answer it.
                    if !interactive {
                        return Ok(tool_execution_contracts::AskResolution::Rejected {
                            reason: "Interactive approval is unavailable in standalone -p".into(),
                        });
                    }
                    // 这个事件是公共的。审批插件接管这次询问时直接给出结论，不再往下传，避免重复向用户询问；
                    // 不接管时让事件继续传给后面的监听。
                    match crate::permission_approval::handle_tool_execute_ask::handle_tool_ask_with_feedback(
                        &handler, &request,
                    )
                    .await
                    {
                        Some((result, feedback)) => {
                            if let (tool_execution_contracts::AskResolution::Allow, Some(feedback)) =
                                (&result, feedback)
                            {
                                super::approval_feedback::record_approval_feedback(
                                    &feedback_context,
                                    request.input().execution().caller().session_id().as_str(),
                                    request.input().execution().call().name.as_str(),
                                    &feedback,
                                )
                                .await;
                            }
                            Ok(result)
                        }
                        None => next.run(request).await,
                    }
                })
            })
            // 用户审批是最后一道处理方：扩展的 permission.ask 与其他策略监听先裁决，
            // 它们不接管时才弹交互审批。
            .options(ListenerOptions::global().priority(i32::MIN)),
        )
        .map_err(std::io::Error::other)?;
        // 7. 关闭时只处理业务状态：取消 Pending 并唤醒等待者。
        // 服务撤回、在途回调和资源清理由 Cordis 负责。
        ctx.defer("cancel-pending-approval-business", move || {
            let permission_approval = permission_approval.clone();
            async move { permission_approval.close().await.map(|_| ()) }
        })
        .map_err(std::io::Error::other)?;
        Ok(())
    }
}
