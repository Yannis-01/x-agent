//! 把 `AskUserQuestion` 发布为 Cordis Service，并登记到工具运行时。
//!
//! 工具运行时是可选依赖：宿主挂载了运行时就把工具登记进去（模型侧因此能发现并
//! 调用它），没有挂载时只发布本插件自己的服务，HTTP 侧的答复与拒绝仍然可用。
//! 两条路径都不会回退成“空答案”——那会让模型把未经用户确认的结果当成真实答复。

use crate::question::{
    ASK_USER_QUESTION_TOOL_NAME, AskUserQuestionTool, NoopQuestionEvents, PendingQuestionStore, QuestionAsked,
    QuestionAskedProperties, QuestionEvent, QuestionEvents, QuestionOrigin, QuestionRejected,
    QuestionRejectedProperties, QuestionReplied, QuestionRepliedProperties,
};
use codeagent_plugin_tool_runtime::{ToolPresentation, ToolSessionDiscoveryService};
use cordis_plugin_sdk::{
    Context, DispatchMode, Event, EventRouting, InjectSpec, Plugin, PluginRunContext, Service,
};
use core_domain_events::EventEnvelope;
use core_runtime_services::http_server::HttpServerService;
use core_runtime_services::public_events::PublicEventMappingService;
use permission_contracts::PermissionExemptToolsService;
use std::sync::Arc;
use tool_execution_contracts::{ScopeKey, ToolCatalog, ToolRegistrationOptions};

/// 已装配的提问工具。HTTP 侧与工具运行时共用同一个实例。
#[derive(Clone)]
pub struct AskUserQuestionService(Arc<AskUserQuestionTool>);

impl Service for AskUserQuestionService {
    const NAME: &'static str = "codeagent.tool.ask-user-question";
}

impl AskUserQuestionService {
    /// 用工具实例包装出可发布的服务。
    pub fn new(tool: AskUserQuestionTool) -> Self {
        Self(Arc::new(tool))
    }

    /// 共用同一个工具实例的引用。
    pub fn tool(&self) -> &AskUserQuestionTool {
        &self.0
    }

    /// 工具的共享句柄。向工具运行时登记时需要它来取得工具定义。
    pub fn shared_tool(&self) -> Arc<AskUserQuestionTool> {
        Arc::clone(&self.0)
    }

    /// 把问答状态变化直接发给宿主事件总线，与权限审批的通知方式一致。
    pub fn cordis_events(context: Context) -> Arc<dyn QuestionEvents> {
        Arc::new(CordisQuestionEvents(context))
    }

    /// 登记到工具运行时；宿主停止时自动注销。
    ///
    /// `scope` 是装配方从运行时取得的授权范围。没有它就不登记：工具运行时不接受
    /// 无主的注册，而 HTTP 侧的服务不受影响。`enabled` 是启用门控的结论：关闭时工具
    /// 仍然登记，但不进入模型可见的工具清单。
    pub fn register(
        &self,
        context: &PluginRunContext,
        runtime: &Arc<tool_execution_contracts::ToolRuntimeService>,
        discovery: &Arc<ToolSessionDiscoveryService>,
        scope: &ScopeKey,
        enabled: bool,
    ) -> Result<(), tool_execution_contracts::ToolRuntimeError> {
        let mut options = ToolRegistrationOptions::new(
            tool_execution_contracts::ToolRegistrationOwner::new(),
            tool_execution_contracts::ToolSourceId::new(crate::PLUGIN_ID)?,
        );
        options.enabled = enabled;
        // 声明为可延迟：开启延迟加载后，模型先经 `ToolSearch` 发现它再调用。
        let presentation = ToolPresentation {
            search_hint: Some("ask the user a question and wait for the answer".to_owned()),
            defer_loading: true,
        };
        let registration =
            discovery.register(scope, self.0.definition()?, options, presentation)?;
        // 问答工具本身就是用户作答的通道：再套一层权限审批只会把提问登记推迟到审批
        // 之后。向权限插件登记豁免；登记表缺席时照常进入权限判断。
        if let Ok(exempt) = context.service_snapshot::<PermissionExemptToolsService>() {
            let source = tool_execution_contracts::ToolSourceId::new(crate::PLUGIN_ID)?;
            let name = tool_execution_contracts::ToolName::new(ASK_USER_QUESTION_TOOL_NAME)?;
            let receipt = permission_contracts::ManagePermissionExemptTools::register(
                exempt.as_ref(),
                source,
                Some(vec![name]),
            );
            let exempt = exempt.clone();
            context
                .defer_sync("ask-user-question-permission-exempt", move || {
                    permission_contracts::ManagePermissionExemptTools::unregister(
                        exempt.as_ref(),
                        &receipt,
                    );
                    Ok::<(), std::io::Error>(())
                })
                .map_err(|_| tool_execution_contracts::ToolRuntimeError::Unavailable)?;
        }
        let runtime = runtime.clone();
        context
            .defer("ask-user-question", move || async move {
                match runtime.unregister(&registration) {
                    Ok(_) | Err(tool_execution_contracts::ToolRuntimeError::Unavailable) => {}
                    Err(error) => return Err(error),
                }
                Ok(())
            })
            .map_err(|_| tool_execution_contracts::ToolRuntimeError::Unavailable)?;
        Ok(())
    }
}

/// 通过 Cordis 上下文发布问答通知事件的出口。
struct CordisQuestionEvents(Context);

impl QuestionEvents for CordisQuestionEvents {
    fn asked(&self, event: QuestionAskedProperties) {
        let session_id = event.session_id.clone();
        let event = envelope::<QuestionAsked>(&session_id, event);
        emit::<QuestionAsked, _>(&self.0, event);
    }
    fn replied(&self, event: QuestionRepliedProperties) {
        let session_id = event.session_id.clone();
        let event = envelope::<QuestionReplied>(&session_id, event);
        emit::<QuestionReplied, _>(&self.0, event);
    }
    fn rejected(&self, event: QuestionRejectedProperties) {
        let session_id = event.session_id.clone();
        let event = envelope::<QuestionRejected>(&session_id, event);
        emit::<QuestionRejected, _>(&self.0, event);
    }
}

/// Wraps the properties of one question event in the unified envelope, using the
/// session the event belongs to.
fn envelope<E: QuestionEvent>(
    session_id: &str,
    properties: E::Properties,
) -> EventEnvelope<E::Properties> {
    E::envelope(
        super::event_envelope::now_event_id(),
        super::event_envelope::now_rfc3339(),
        session_id,
        properties,
    )
}

/// 发布一条问答通知事件；没有监听者时不做任何事。
fn emit<E: Event<Args = T, Output = ()>, T: Clone>(context: &Context, payload: T) {
    if let Ok(dispatch) =
        context.dispatch::<E>(EventRouting::Broadcast, payload, DispatchMode::Emit)
    {
        let _ = dispatch.emit_contained(|_| {});
    }
}

/// 工具的宿主配置：挂起表、事件出口，以及登记到工具运行时所用的授权范围。
pub struct AskUserQuestionConfig {
    /// 进程内的挂起表；HTTP 侧与执行体共用同一份。
    pub store: PendingQuestionStore,
    /// 是否把提问、答复与拒绝发给宿主事件总线。关闭时只有 HTTP 轮询可见。
    pub emit_events: bool,
    /// 提问的归属（工作目录与资源所有者），由装配方给出。
    ///
    /// 与文件、Shell 工具的工作目录一样来自装配而不是调用上下文：事件按目录过滤，
    /// 归属按所有者校验，模型无法通过参数把提问记到别人名下。
    pub origin: QuestionOrigin,
    /// 工具运行时的授权范围；为 `None` 时不向运行时登记，只发布本插件的服务。
    pub tool_scope: Option<ScopeKey>,
    /// 启用门控，对应设计里的 `checkAskUserEnabled`。
    ///
    /// 设计要求 ACP 模式下客户端未声明表单交互能力（`elicitation.form`）时工具不可
    /// 见。该协商由接入层完成，结论通过这里交给插件：为 `false` 时工具仍登记但不
    /// 对模型可见，事件与 HTTP 侧不受影响。
    pub enabled: bool,
}

impl Default for AskUserQuestionConfig {
    fn default() -> Self {
        Self {
            store: PendingQuestionStore::new(),
            emit_events: true,
            origin: QuestionOrigin {
                directory: String::new(),
                owner_id: String::new(),
            },
            tool_scope: None,
            enabled: true,
        }
    }
}

/// 发布提问工具的插件。
pub struct AskUserQuestionToolPlugin;

impl Plugin for AskUserQuestionToolPlugin {
    type Config = AskUserQuestionConfig;
    type Input = AskUserQuestionConfig;
    type PrepareError = std::io::Error;
    type ApplyError = std::io::Error;

    fn name(&self) -> &str {
        AskUserQuestionService::NAME
    }

    /// 归属不完整时拒绝挂载：否则工具照样登记，却会把提问记到一个谁也查不到的
    /// 所有者下，用户看不到卡片，等待方也等不到答复。
    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        config
            .origin
            .validate()
            .map_err(|detail| std::io::Error::new(std::io::ErrorKind::InvalidInput, detail))?;
        Ok(config)
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        // 工具运行时与 HTTP 服务都是可选依赖：前者挂载后把工具登记进去，后者
        // 挂载后在本代次登记问答路由。
        InjectSpec::none()
            .optional::<tool_execution_contracts::ToolRuntimeService>()
            .optional::<ToolSessionDiscoveryService>()
            .optional::<PermissionExemptToolsService>()
            .optional::<HttpServerService>()
            .optional::<PublicEventMappingService>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), std::io::Error> {
        let events: Arc<dyn QuestionEvents> = if config.emit_events {
            AskUserQuestionService::cordis_events(context.context().clone())
        } else {
            Arc::new(NoopQuestionEvents)
        };
        let service = Arc::new(AskUserQuestionService::new(AskUserQuestionTool::new(
            config.store.clone(),
            events,
            config.origin.clone(),
        )));
        context
            .provide(service.clone())
            .map_err(std::io::Error::other)?;
        // 传输适配器在场时登记问答事件的公开投影；适配器缺席不影响问答服务本身。
        if let Ok(registry) = context.service_snapshot::<PublicEventMappingService>() {
            super::public_events::register(&context, &registry)?;
        }
        // HTTP 服务在场时登记问答域的三个接口；登记失败即阻止本代次激活。
        if let Ok(http) = context.service_snapshot::<HttpServerService>() {
            let registrar = http
                .registrar_for(&context)
                .map_err(std::io::Error::other)?;
            crate::http::register(&context, &registrar, context.context().clone())?;
        }
        // 退役时先关闭这一代次的提问入口，再把仍在等待的提问按取消收口：工具注册
        // 虽然已经注销，但已启动的执行体仍持有工具句柄并在等答复，如果只注销注册，
        // 这些问题会留在挂起表里，等待方也收不到终态。
        let store = config.store.clone();
        context
            .defer_sync("ask-user-question-pending", move || {
                store.close(crate::question::CANCELLED_REASON);
                Ok::<(), std::io::Error>(())
            })
            .map_err(std::io::Error::other)?;
        // 工具运行时已挂载且装配方给了授权范围时才登记；否则只提供服务。
        if let (Ok(runtime), Some(scope)) = (
            context.service_snapshot::<tool_execution_contracts::ToolRuntimeService>(),
            config.tool_scope.clone(),
        ) {
            let Ok(discovery) = context.service_snapshot::<ToolSessionDiscoveryService>() else {
                return Ok(());
            };
            service
                .register(&context, &runtime, &discovery, &scope, config.enabled)
                .map_err(std::io::Error::other)?;
        }
        Ok(())
    }
}
