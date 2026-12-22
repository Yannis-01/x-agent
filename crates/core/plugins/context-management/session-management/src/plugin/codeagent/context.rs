//! `context` 的 Cordis 适配入口：把 Context 绑定进 `ContextService` 并发布到运行代次。
//!
//! 服务类型由共享契约层 `core-services` 定义，本 crate 只负责生命周期：
//! `prepare` 生成运行输入 → `inject` 声明服务依赖 → `apply` 注册会话事件监听、提供服务实例；
//! 调用方只依赖 `core-services` 即可按 `ContextService::NAME` 解析，不需要依赖本插件。

use std::collections::HashMap;
use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use agent_runtime_contracts::execution_and_scheduling::Phase;
use agent_runtime_contracts::services::execution_and_scheduling::events::{
    AgentLoopStart, AgentLoopStartEvent, EventEnvelope, LoopStageEvent,
};
use agent_runtime_contracts::services::execution_and_scheduling::{
    LoopStage, LoopStageNotification,
};
use cac_llm_contracts::{ModelRequestFinishedArgs, ModelRequestFinishedEvent};
use context_management_contracts::ToolCatalogService;
use context_management_contracts::context::ContextContextApi;
use context_management_contracts::context::message_adapter::{
    MessageAdapterRegistration, MessageAdapterService,
};
use context_management_contracts::context::service::{
    ContextAttachmentsService, ContextPromptService, ContextService, ContextTokenMeterService,
};
use context_management_contracts::context::system_prompt_request::{
    SYSTEM_PROMPT_REQUEST_KEY, SystemPromptRequest,
};
use context_management_contracts::session::service::session_meta_cwd::events::SessionCwdChangeEvent;
use context_management_contracts::session::service::{
    SessionClosedEvent, SessionCreatedEvent, SessionDeletedEvent, SessionInfoGetEvent,
    SessionService, SessionStateRestoredEvent, SessionViewLogService,
};
use cordis_plugin_sdk::{
    InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, ResourceError, Service,
    ServiceLookupError,
};
use core_runtime_services::http_server::HttpServerService;
use model_access_contracts::LlmRuntimeService;
use model_selection_contracts::services::ModelSelector;

use crate::codeagent::context::usage_store::{SqliteUsageStore, UsageRow};
use crate::codeagent::context::{Context, MessageAdapters, SessionPublicFacts, ToolPhaseTracker};
use crate::codeagent::event_envelope::unpack;
use crate::codeagent::session::config::config_home;
use context_management_contracts::session::session::ParentType;

/// 日志 target。
const LOG_TARGET: &str = "codeagent_context";

#[path = "context_http.rs"]
mod context_http;

/// `ContextPlugin` 挂载失败的原因：依赖服务不可用，或 `ContextService` / 监听注册被拒。
#[derive(Debug, thiserror::Error)]
pub enum ContextPluginError {
    #[error("context dependency unavailable")]
    Lookup(#[from] ServiceLookupError),
    #[error("cannot register context service")]
    Registration(#[from] ResourceError),
    #[error("context http endpoint registration failed")]
    Http(#[from] std::io::Error),
}

/// 挂载 `ContextService` 的 Cordis 插件。
pub struct ContextPlugin;

/// `ContextPlugin` 的运行配置。
#[derive(Clone, Debug)]
pub struct ContextPluginConfig {
    /// 会话配置根目录；`usage.db` 落在其下。
    pub config_home: PathBuf,
}

impl ContextPluginConfig {
    /// 使用指定配置根目录构造配置。
    pub fn new(config_home: impl Into<PathBuf>) -> Self {
        Self {
            config_home: config_home.into(),
        }
    }

    /// 解析用量数据库文件：`{config_home}/usage.db`。
    pub fn resolve_usage_db_path(&self) -> PathBuf {
        self.config_home.join("usage.db")
    }
}

impl Default for ContextPluginConfig {
    fn default() -> Self {
        Self::new(config_home())
    }
}

impl Plugin for ContextPlugin {
    type Config = ContextPluginConfig;
    type Input = ContextPluginConfig;
    type PrepareError = Infallible;
    type ApplyError = ContextPluginError;

    fn name(&self) -> &str {
        ContextService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .require::<SessionService>()
            .require::<ContextPromptService>()
            .optional::<HttpServerService>()
            .optional::<ContextTokenMeterService>()
            .optional::<SessionViewLogService>()
            .optional::<crate::codeagent::context_token_meter::ContextTokenBreakdownService>()
            .optional::<ToolCatalogService>()
            .optional::<ContextAttachmentsService>()
            // 窗口上限以模型服务为准：缺席时回退计量服务。
            .optional::<LlmRuntimeService>()
            .optional::<core_runtime_services::llm::SessionModelRoutes>()
            .optional::<ModelSelector>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let session = context.service_snapshot::<SessionService>()?;
        let prompt = context.service_snapshot::<ContextPromptService>()?;
        let run = context.clone();
        // 消息适配器登记表由本插件创建：一份交给 Context 在转换后求值，一份随服务发布给
        // 其他插件（例如 compact-range）登记改写函数。
        let message_adapters = Arc::new(MessageAdapters::default());
        let tool_phase = Arc::new(ToolPhaseTracker::default());
        let api = Arc::new(Context::new(
            Arc::clone(&session),
            prompt,
            run,
            Arc::clone(&message_adapters),
            Arc::clone(&tool_phase),
        ));
        register_recovery(&context, &api)?;
        register_usage(&context, &api)?;
        register_tool_phase(&context, &api)?;
        register_system_prompt(&context, &api)?;
        register_session_usage(&context, &session)?;
        register_model_request_usage(&context, config.resolve_usage_db_path())?;
        let service = Arc::new(ContextService {
            api: Box::new((*api).clone()),
        });
        // HTTP 端点依赖宿主是否提供 HTTP 服务：提供时注册，未提供时插件照常发布服务。
        if let Ok(http) = context.service_snapshot::<HttpServerService>() {
            let registrar = http.registrar_for(&context)?;
            // 会话模型在请求时解析，句柄用根视图：它不随 apply 代次失效。
            context_http::register(
                &context,
                &registrar,
                Arc::clone(&service),
                Arc::clone(&api),
                context.context().root(),
                Some(Arc::clone(&session)),
            )?;
        } else {
            // 宿主没有提供 HTTP 服务：插件照常激活，但一个端点都没注册。
            agent_telemetry::event!(Info, "session_http_endpoints_not_registered");
            tracing::info!(
                target: LOG_TARGET,
                plugin_name = ContextService::NAME,
                "error.type" = "service_unavailable",
                "session_http_endpoints_not_registered"
            );
        }
        let registration: Arc<dyn MessageAdapterRegistration> = message_adapters.clone();
        context.provide(Arc::new(MessageAdapterService { api: registration }))?;
        context.provide(service)?;
        Ok(())
    }
}

/// 订阅模型请求成功结束事件，把本次请求用量写入独立的 `usage` SQLite 表。
///
/// 存储按需打开；写入失败只记固定日志，不影响下游 hook 决策。
fn register_model_request_usage(
    context: &PluginRunContext,
    db_path: PathBuf,
) -> Result<(), ResourceError> {
    let store = Arc::new(Mutex::new(None::<SqliteUsageStore>));
    context.on(Listener::<ModelRequestFinishedEvent>::around(
        move |_ctx, args: ModelRequestFinishedArgs, next| {
            let store = Arc::clone(&store);
            let db_path = db_path.clone();
            Box::pin(async move {
                record_usage(&store, &db_path, usage_row(&args));
                next.run(args).await
            })
        },
    )
    .options(ListenerOptions::global()))?;
    Ok(())
}

/// 把事件载荷映射成 `usage` 表的一行。
fn usage_row(args: &ModelRequestFinishedArgs) -> UsageRow {
    let metadata = args.call.as_ref().map(|call| &call.metadata);
    UsageRow {
        session_id: metadata.and_then(|metadata| non_empty(metadata.session_id.as_ref())),
        agent_id: metadata.and_then(|metadata| non_empty(metadata.agent_id.as_ref())),
        provider: args.model.provider_id.clone().unwrap_or_default(),
        model: args.model.model_id.clone(),
        input_token: args.reply.usage.input_tokens,
        output_token: args.reply.usage.output_tokens,
        cache_read: args.reply.usage.cached_input_tokens,
        cache_create: 0_u64,
        request_id: args.reply.message_id.clone().unwrap_or_default(),
    }
}

fn non_empty(value: Option<&String>) -> Option<String> {
    value.filter(|value| !value.is_empty()).cloned()
}

fn record_usage(store: &Mutex<Option<SqliteUsageStore>>, db_path: &Path, row: UsageRow) {
    let mut guard = match store.lock() {
        Ok(guard) => guard,
        Err(_) => {
            log_usage_write_failed("lock");
            return;
        }
    };
    if guard.is_none() {
        match SqliteUsageStore::open(db_path) {
            Ok(opened) => *guard = Some(opened),
            Err(_) => {
                log_usage_write_failed("open");
                return;
            }
        }
    }
    if guard
        .as_ref()
        .is_some_and(|store| store.insert(&row).is_err())
    {
        log_usage_write_failed("write");
    }
}

fn log_usage_write_failed(stage: &'static str) {
    agent_telemetry::event!(Warn, "context_usage_record_failed");
    tracing::warn!(
        target: LOG_TARGET,
        stage,
        "context_usage_record_failed"
    );
}

/// 订阅轮次阶段，在轮次结束补发 `session-management/context/usage`：此时本轮模型回复已落库，可以读到最新的
/// API usage。轮次开始时记下当时的用量锚点，轮尾只发布本轮新出现的锚点：本轮没有模型回复
/// 或回复失败时不把上一轮的用量再发一次。
fn register_usage(context: &PluginRunContext, api: &Arc<Context>) -> Result<(), ResourceError> {
    context.on(Listener::<LoopStageEvent>::observer({
        let api = Arc::clone(api);
        // 各运行在轮次开始时的用量锚点，轮次结束时取走；观察器是异步的，状态要能跨 await
        // 转移进每次调用的 future，因此用 Arc 共享而不是借用。
        let anchors_at_start = Arc::new(Mutex::new(HashMap::new()));
        move |_, envelope: EventEnvelope<LoopStageNotification>| {
            let payload = envelope.properties;
            let key = (payload.session_id.clone(), payload.run_id);
            let api = Arc::clone(&api);
            let anchors = Arc::clone(&anchors_at_start);
            async move {
                match payload.stage {
                    LoopStage::TurnStart => {
                        let anchor = api.usage_anchor(&payload.session_id);
                        anchors
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .insert(key, anchor);
                    }
                    LoopStage::TurnEnd => {
                        // 没有看到本轮开始就没有开始时的锚点，无法判定用量是否属于本轮：
                        // 不发布。
                        let anchor = anchors
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .remove(&key);
                        if let Some(anchor_at_start) = anchor {
                            api.publish_usage(&payload.session_id, anchor_at_start)
                                .await;
                        }
                    }
                    _ => {}
                }
                Ok(())
            }
        }
    })
    .options(ListenerOptions::global()))?;
    Ok(())
}

/// 订阅轮次阶段，维护每个会话当前正在执行的工具调用标识。
///
/// `Before(ToolExecution)` 登记本轮回复里的调用；`After(ToolExecution)` 与运行/轮次收尾
/// 清除登记。上下文组装据此把在途调用从请求里移除，而不是补成“结果丢失”。
fn register_system_prompt(
    context: &PluginRunContext,
    api: &Arc<Context>,
) -> Result<(), ResourceError> {
    context.on(Listener::<AgentLoopStartEvent>::observer({
        let api = Arc::clone(api);
        move |_, envelope: EventEnvelope<AgentLoopStart>| {
            let api = Arc::clone(&api);
            async move {
                let start = envelope.properties;
                let request = start
                    .agent_context
                    .extras
                    .as_ref()
                    .and_then(|extras| extras.get(SYSTEM_PROMPT_REQUEST_KEY))
                    .and_then(|value| {
                        serde_json::from_value::<SystemPromptRequest>(value.clone()).ok()
                    })
                    .filter(|request| !request.is_empty());
                let Some(request) = request else {
                    return Ok(());
                };
                if write_system_prompt(&api, &start.session_id, &request)
                    .await
                    .is_err()
                {
                    agent_telemetry::event!(Warn, "system_prompt_write_failed_at_loop_start");
                    tracing::warn!(target: LOG_TARGET, "system_prompt_write_failed_at_loop_start");
                }
                Ok(())
            }
        }
    })
    .options(ListenerOptions::global()))?;
    Ok(())
}

/// 依次调用 `set_system_prompt` 与 `append_system_prompt`：替换先于追加，没传的一项不触碰。
async fn write_system_prompt(
    api: &Context,
    session_id: &core_contracts::SessionId,
    request: &SystemPromptRequest,
) -> Result<(), context_management_contracts::context::ViewError> {
    if let Some(system) = request.system.as_ref() {
        api.set_system_prompt(session_id, Some(system.clone()))
            .await?;
    }
    if let Some(append) = request.append.as_ref() {
        api.append_system_prompt(session_id, Some(append.clone()))
            .await?;
    }
    Ok(())
}

fn register_tool_phase(
    context: &PluginRunContext,
    api: &Arc<Context>,
) -> Result<(), ResourceError> {
    let api = Arc::clone(api);
    context.on(Listener::<LoopStageEvent>::observer(
        move |_, envelope: EventEnvelope<LoopStageNotification>| {
            let payload = envelope.properties;
            match payload.stage {
                LoopStage::Before(Phase::ToolExecution) => {
                    api.begin_tool_execution(&payload.session_id);
                }
                LoopStage::After {
                    phase: Phase::ToolExecution,
                    ..
                }
                | LoopStage::LoopStart
                | LoopStage::TurnStart
                | LoopStage::TurnEnd
                | LoopStage::LoopEnd { .. } => {
                    api.end_tool_execution(&payload.session_id);
                }
                _ => {}
            }
            async { Ok(()) }
        },
    )
    .options(ListenerOptions::global()))?;
    Ok(())
}

/// 在 `post/session/get` 上补齐会话对象的累计 `tokens`。
///
/// 用量归本插件：会话端点在返回前派发 waterfall，这里按会话消息里的 API usage 求和后写进
/// 响应体。只填空缺的键——前面的订阅方已经写入 `tokens` 时保持原样。读消息失败只留痕，
/// 详情其余字段照常返回。
fn register_session_usage(
    context: &PluginRunContext,
    sessions: &Arc<SessionService>,
) -> Result<(), ResourceError> {
    let sessions = Arc::clone(sessions);
    let view_log = context.service_snapshot::<SessionViewLogService>().ok();
    context.on(Listener::<SessionInfoGetEvent>::around(
        move |_ctx, mut body: serde_json::Value, next| {
            let sessions = Arc::clone(&sessions);
            let view_log = view_log.clone();
            Box::pin(async move {
                fill_session_usage(&sessions, view_log.as_ref(), &mut body).await;
                next.run(body).await
            })
        },
    )
    .options(ListenerOptions::global()))?;
    Ok(())
}

/// 把累计用量写进会话响应体；响应体没有 `id` 或读不到消息时不做任何事。
async fn fill_session_usage(
    sessions: &SessionService,
    view_log: Option<&Arc<SessionViewLogService>>,
    body: &mut serde_json::Value,
) {
    if body.get("tokens").is_some() {
        return;
    }
    let Some(session_id) = body
        .get("id")
        .and_then(serde_json::Value::as_str)
        .map(|id| core_contracts::SessionId::from(id.to_owned()))
    else {
        return;
    };
    if let Some(service) = view_log {
        let outcome = match service.api.view_log(&session_id).await {
            Ok(view) => {
                crate::codeagent::context::session_usage::sum_session_usage_from_view(view.as_ref())
            }
            Err(error) => Err(error),
        };
        match outcome {
            Ok(Some(tokens)) => {
                body["tokens"] = tokens;
                return;
            }
            Ok(None) => return,
            Err(_) => {
                agent_telemetry::event!(
                    Debug,
                    "session_usage_view_log_unavailable",
                    session_id = &session_id,
                );
                tracing::debug!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    "error.type" = "view_log",
                    "session_usage_view_log_unavailable"
                );
            }
        }
    }
    match sessions.api.get_session_messages(&session_id, None) {
        Ok(view) => {
            if let Some(tokens) =
                crate::codeagent::context::session_usage::sum_session_usage(&view.messages)
            {
                body["tokens"] = tokens;
            }
        }
        Err(_) => {
            agent_telemetry::event!(Debug, "session_usage_unavailable", session_id = &session_id);
            tracing::debug!(
                target: LOG_TARGET,
                session_id = %session_id,
                "error.type" = "session_read",
                "session_usage_unavailable"
            );
        }
    }
}

/// 订阅会话创建/恢复事件补登记上下文句柄：插件重启后存活会话不会再走
/// `create_session_context`，只有事件能告诉本插件这些会话应当可读。
/// 会话关闭时撤销登记：会话已离开会话插件的内存，下一次使用必须重新走
/// `create_session_context` 的恢复路径，而不是继续拿旧句柄去读。
/// 事件来自其他插件，按全局监听注册；登记失败不阻断会话事件发布方。
/// 创建/恢复载荷里的目录与父子关系一并登记为公开事实，供轮尾用量信封带出。
fn register_recovery(context: &PluginRunContext, api: &Arc<Context>) -> Result<(), ResourceError> {
    context.on(Listener::<SessionCreatedEvent>::observer({
        let api = Arc::clone(api);
        move |_, envelope| {
            let (session_id, payload) = unpack(envelope);
            api.register_session(&session_id);
            api.register_public_facts(
                &session_id,
                SessionPublicFacts {
                    directory: payload.cwd.to_string_lossy().into_owned(),
                    parent_session_id: payload
                        .parent_session_id
                        .as_ref()
                        .map(|parent| parent.as_str().to_owned()),
                    parent_type: parent_type_text(Some(payload.parent_type)),
                },
            );
            async { Ok(()) }
        }
    })
    .options(ListenerOptions::global()))?;
    context.on(Listener::<SessionStateRestoredEvent>::observer({
        let api = Arc::clone(api);
        move |_, envelope| {
            let (session_id, payload) = unpack(envelope);
            api.register_session(&session_id);
            api.register_public_facts(
                &session_id,
                SessionPublicFacts {
                    directory: payload.cwd.to_string_lossy().into_owned(),
                    parent_session_id: payload
                        .parent_session_id
                        .as_ref()
                        .map(|parent| parent.as_str().to_owned()),
                    parent_type: parent_type_text(payload.parent_type),
                },
            );
            async { Ok(()) }
        }
    })
    .options(ListenerOptions::global()))?;
    context.on(Listener::<SessionClosedEvent>::observer({
        let api = Arc::clone(api);
        move |_, envelope| {
            let (session_id, _) = unpack(envelope);
            api.unregister_session(&session_id);
            async { Ok(()) }
        }
    })
    .options(ListenerOptions::global()))?;
    // 删除未打开的会话时不会发 closed，只发 deleted；清理保持幂等。
    context.on(Listener::<SessionDeletedEvent>::observer({
        let api = Arc::clone(api);
        move |_, envelope| {
            let (session_id, _) = unpack(envelope);
            api.unregister_session(&session_id);
            async { Ok(()) }
        }
    })
    .options(ListenerOptions::global()))?;
    // 目录切换同步刷新会话公开事实里的目录，用量增量信封据此带上新工作区。
    context.on(Listener::<SessionCwdChangeEvent>::observer_sync({
        let api = Arc::clone(api);
        move |_, envelope| {
            let (session_id, payload) = unpack(envelope);
            api.update_public_directory(&session_id, payload.directory.as_path());
            Ok(())
        }
    })
    .options(ListenerOptions::global()))?;
    Ok(())
}

/// 父子关系形态的序列化取值（与载荷上 `ParentType` 的 serde 形态一致）。
fn parent_type_text(parent_type: Option<ParentType>) -> Option<String> {
    parent_type.and_then(|parent_type| {
        serde_json::to_value(parent_type)
            .ok()
            .and_then(|value| value.as_str().map(str::to_owned))
    })
}
