//! `execution_plans` 的 Cordis 适配器。
//!
//! 适配层只声明上游依赖与生命周期；goal 的状态迁移、持久化、用量核算、续推判断都在
//! [`crate::goal`] 里。Service 名不是插件身份：逻辑插件身份见 [`crate::DESCRIPTOR`]。
//!
//! # 装配顺序
//!
//! [`apply`](Plugin::apply) 固定按下列顺序执行，任何一步失败都不留下装配了一半的状态：
//!
//! 1. **解析四个必需服务**：工具运行时、对话运行时、会话服务、会话元数据服务。任何一个缺席都
//!    失败，此时还没有发布任何东西。
//! 2. **构造业务接口**，把目标更新事件接到这个代次上。
//! 3. **构造续推监听器**：评估器和会话服务在此时交给它。
//! 4. **登记三个事件监听器**：Turn 用量核算、续推询问、工具可见性。
//! 5. **发布业务接口**。
//! 6. **注册两个工具**并保留注册回执。
//! 7. **登记 `/goal` 命令**（斜杠命令注册表在位时）。
//! 8. **登记 HTTP 路由**（HTTP 服务在位时）。
//! 9. **登记清理动作**：注销并排空两个工具，清空业务接口的进程内状态。
//!
//! 三个可选服务都不在装配开始时解析：`/goal` 命令和 HTTP 路由在登记各自的入口时解析。模型选择
//! 服务在装配时钉住并交给评估器；模型运行时仍由它每次调用时解析。
//!
//! # 可选的服务各自影响什么
//!
//! - **模型运行时**不在位时，评估器和暂停验证器仍被构造，只是每次调用都返回“不可用”：声明的
//!   完成按评估失败处理，模型请求的暂停不被允许（设计 11.3 节）。
//! - **模型选择服务**不在位时，评估器和暂停验证器同样按角色阶段不可用处理。
//! - **斜杠命令注册表**不在位时不登记 `/goal` 命令。
//! - **HTTP 服务**不在位时不登记 `POST /api/v2/session/{session_id}/goal`。
//!
//! # 为什么在装配时取服务的 `Arc`
//!
//! 这些句柄要交给**长期存活**的对象（监听器、工具定义、清理闭包），它们的生命周期比一次调用长
//! 得多。`ServiceRef` 的租约按调用边界设计，装进这些对象里会一直占着提供方的资源，直到整代退出。
//! 在 `apply` 里取一次 `Arc`，等价于“这一代钉住这份服务实例”。
//!
//! # 配置
//!
//! [`ExecutionPlansConfig`] 带来工具授权域（两个目标工具注册到它的根作用域下）和一个可选的评估器。
//! 评估器只在测试里替换：生产环境一律用基于模型调用的 [`ModelGoalEvaluator`](crate::goal::evaluation::ModelGoalEvaluator)。

use std::convert::Infallible;
use std::sync::Arc;

use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use context_management_contracts::context::service::context_attachments::ContextAttachmentsService;
use context_management_contracts::session::service::{SessionMetaService, SessionService};
use cordis_plugin_sdk::{
    InjectSpec, Plugin, PluginRunContext, ResourceError, Service, ServiceLookupError,
};
use core_contracts::ModelRole;
use skill_command_contracts::SlashCommandRegistryService;

use crate::goal::attachments::register_goal_context_serializer;
use crate::goal::command::{COMMAND_DESCRIPTION, COMMAND_NAME, GoalCommand};
use crate::goal::continuation::{
    GoalContinuationListener, GoalTurnAccounting, mount_continuation, mount_turn_accounting,
};
use crate::goal::evaluation::{GoalEvaluator, ModelGoalEvaluator};
use crate::goal::events::goal_update_notifier;
use crate::goal::http;
use crate::goal::model_text::ModelServiceTextCompletion;
use crate::goal::service::{GoalService, GoalServiceHandle};
use crate::goal::visibility::mount_visibility;
use core_runtime_services::public_events::PublicEventMappingService;

mod factory;
mod public_events;
mod tools;
pub use factory::{Activation, Factory};

/// execution-plans 插件挂载时需要的配置。
pub struct ExecutionPlansConfig {
    /// 工具授权域。两个目标工具注册到它的根作用域下。
    pub tool_authority: Arc<tool_execution_contracts::ToolAuthority>,
    /// 替换默认评估器的评估器。只在测试里使用；为 `None` 时用基于模型调用的默认评估器。
    pub evaluator: Option<Arc<dyn GoalEvaluator>>,
    /// Workflow 装配参数；`None` 时不挂载 Workflow（工具与路由都不出现）。
    pub workflow: Option<WorkflowAssembly>,
}

/// Workflow 子系统的装配参数。
pub struct WorkflowAssembly {
    /// 用户级配置根（脚本与运行产物都在它下面）。
    pub config_home: std::path::PathBuf,
    /// 当前项目根（项目级脚本与产物净化键）。
    pub project_root: std::path::PathBuf,
}

/// `execution_plans` 插件的装配错误。
///
/// 错误信息是固定的几句话，不带上游错误的原文：上游错误可能含本机路径。
#[derive(Debug)]
pub enum ExecutionPlansPluginError {
    /// 声明的上游服务在装配时不可用。
    Dependency(ServiceLookupError),
    /// 登记监听器、登记代次任务或发布业务接口失败。
    Resource(ResourceError),
    /// `/goal` 命令没能登记到斜杠命令注册表上，例如名称已被占用。
    CommandRegistration,
    /// 目标的 HTTP 路由没能登记到 HTTP 服务上。
    RouteRegistration,
    /// 一个目标工具没能注册到工具运行时上。
    ToolRegistration,
    /// 公开事件映射没能登记到传输适配器上。
    PublicEvents,
    /// Workflow 子系统没能完成装配（端口缺失以外的失败）。
    Workflow,
}

impl std::fmt::Display for ExecutionPlansPluginError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Dependency(_) => f.write_str("execution_plans dependency unavailable"),
            Self::Resource(_) => f.write_str("execution_plans resource registration failed"),
            Self::CommandRegistration => f.write_str("the /goal command could not be registered"),
            Self::RouteRegistration => f.write_str("the goal HTTP route could not be registered"),
            Self::ToolRegistration => f.write_str("a goal tool could not be registered"),
            Self::PublicEvents => f.write_str("the public event mappings could not be registered"),
            Self::Workflow => f.write_str("the workflow subsystem could not be assembled"),
        }
    }
}

impl std::error::Error for ExecutionPlansPluginError {}

impl From<ServiceLookupError> for ExecutionPlansPluginError {
    fn from(error: ServiceLookupError) -> Self {
        Self::Dependency(error)
    }
}

impl From<ResourceError> for ExecutionPlansPluginError {
    fn from(error: ResourceError) -> Self {
        Self::Resource(error)
    }
}

/// 执行计划与目标闭环插件本体。
pub struct ExecutionPlansPlugin;

impl Plugin for ExecutionPlansPlugin {
    type Config = ExecutionPlansConfig;
    type Input = ExecutionPlansConfig;
    type PrepareError = Infallible;
    type ApplyError = ExecutionPlansPluginError;

    fn name(&self) -> &str {
        crate::PLUGIN_ID
    }

    /// 配置不需要校验：工具授权域由宿主签发，评估器为空时用默认的。
    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(config)
    }

    /// 上游依赖声明。
    ///
    /// 四个必需的服务构成 goal 的工作面：工具注册与执行、代理运行、会话消息、会话元数据。它们还没
    /// 有全部发布时插件停在等待依赖上，不激活。其余四个是可选的，各自只影响一个入口或一项能力，
    /// 见模块说明。
    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .require::<tool_execution_contracts::ToolRuntimeService>()
            .require::<AgentRuntimeService>()
            .require::<SessionService>()
            .require::<SessionMetaService>()
            .optional::<model_access_contracts::LlmRuntimeService>()
            .optional::<model_selection_contracts::services::ModelSelector>()
            .optional::<ContextAttachmentsService>()
            .optional::<SlashCommandRegistryService>()
            .optional::<core_runtime_services::http_server::HttpServerService>()
            // 传输适配器在场时登记 `session.goal.updated` 的公开投影；缺席时目标事件仍照常发布。
            .optional::<PublicEventMappingService>()
    }

    /// 装配：构造业务接口与续推监听器，登记三个监听器，发布业务接口，注册两个工具，然后登记
    /// 两个对外入口和清理动作。
    ///
    /// 顺序与失败语义见模块文档。必需的服务缺席时返回错误，并且**不**发布任何东西；工具注册
    /// 失败时，已经注册的工具在返回错误之前撤回。
    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), ExecutionPlansPluginError> {
        // 1. 必需服务：任何一个缺席都直接失败，此时还没有登记或发布任何东西。
        let tool_runtime = required::<tool_execution_contracts::ToolRuntimeService>(&context)?;
        let runtime = required::<AgentRuntimeService>(&context)?;
        let session = required::<SessionService>(&context)?;
        let meta = required::<SessionMetaService>(&context)?;

        // 2. 业务接口：运行时与会话消息服务无条件注入（它们是必需依赖），目标更新事件发布到
        // 这个代次上。附件服务可选：在位时登记 goal 上下文的序列化器；缺席时只记 WARN。
        let attachments = optional::<ContextAttachmentsService>(&context);
        if let Some(service) = &attachments {
            register_goal_context_serializer(service);
        } else {
            tracing::warn!(
                "the context attachments service is absent; the goal context serializer is skipped"
            );
        }
        let service = GoalService::new(meta)
            .with_runtime(runtime)
            .with_session(Arc::clone(&session));
        service.set_notifier(goal_update_notifier(&context));
        let service = Arc::new(service);
        if let Ok(registry) = context.service_snapshot::<PublicEventMappingService>() {
            public_events::register(&context, &registry)
                .map_err(|_| ExecutionPlansPluginError::PublicEvents)?;
        }

        // 3. 续推监听器：配置给了评估器就用它（只在测试里），否则用基于模型调用的默认评估器。
        let evaluator: Arc<dyn GoalEvaluator> = match &config.evaluator {
            Some(evaluator) => Arc::clone(evaluator),
            None => {
                let selector =
                    optional::<model_selection_contracts::services::ModelSelector>(&context);
                Arc::new(ModelGoalEvaluator::new(
                    Arc::new(
                        ModelServiceTextCompletion::new(context.context().clone())
                            .with_selector(selector),
                    ),
                    ModelRole::Main,
                ))
            }
        };
        let listener = GoalContinuationListener::new(Arc::clone(&service))
            .with_evaluator(evaluator)
            .with_session(Arc::clone(&session));

        // 4. 三个事件监听器。登记由插件代次持有，代次退出时自动撤销，装配不保留登记句柄。
        mount_turn_accounting(
            &context,
            Arc::new(GoalTurnAccounting::new(Arc::clone(&service))),
        )?;
        mount_continuation(&context, Arc::new(listener))?;
        mount_visibility(&context)?;

        // 5. 发布业务接口：此后本代次对外可见。
        context.provide(Arc::new(GoalServiceHandle(Arc::clone(&service))))?;

        // 6. 注册两个工具。任何一个失败都撤回已经注册的那个，本代次装配失败。
        let scope = config.tool_authority.root_scope();
        let registrations = tools::register_goal_tools(&tool_runtime, &scope, Arc::clone(&service))
            .await
            .map_err(|_| ExecutionPlansPluginError::ToolRegistration)?;

        // 7. `/goal` 命令。
        if let Err(error) = register_command(&context, Arc::clone(&service)) {
            tools::retire_tools(&tool_runtime, &registrations).await;
            return Err(error);
        }
        // 8. HTTP 路由。
        if let Err(error) = register_route(&context, Arc::clone(&service)) {
            tools::retire_tools(&tool_runtime, &registrations).await;
            return Err(error);
        }
        // 8b. Workflow：端口在位时注册工具与路由；失败撤回目标工具，整体装配失败。
        if let Some(assembly) = &config.workflow
            && let Err(error) = mount_workflow(&context, &tool_runtime, &scope, assembly).await
        {
            tools::retire_tools(&tool_runtime, &registrations).await;
            return Err(error);
        }

        // 9. 清理动作。代次已经关闭时登记不上：清理动作不会再被调用，这里直接撤回工具。
        if let Err(error) = tools::defer_cleanup(
            &context,
            Arc::clone(&tool_runtime),
            registrations.clone(),
            Arc::clone(&service),
        ) {
            tools::retire_tools(&tool_runtime, &registrations).await;
            return Err(ResourceError::from(error).into());
        }
        Ok(())
    }
}

/// 解析一个必需服务并钉住它的 `Arc`；缺席时的错误文案固定，只带服务名。
fn required<S: Service>(context: &PluginRunContext) -> Result<Arc<S>, ExecutionPlansPluginError> {
    context
        .get::<S>()
        .map(|reference| {
            reference
                .trace(context.context().clone())
                .original()
                .clone()
        })
        .map_err(ExecutionPlansPluginError::Dependency)
}

/// 解析一个可选服务并钉住它的 `Arc`；缺席时返回 `None`。
fn optional<S: Service>(context: &PluginRunContext) -> Option<Arc<S>> {
    context.get::<S>().ok().map(|reference| {
        reference
            .trace(context.context().clone())
            .original()
            .clone()
    })
}

/// 在斜杠命令注册表上登记 `/goal`。
///
/// 注册表不在位时不登记，其余功能照常工作。注册句柄交给一个与插件代次同寿命的任务：代次退出时
/// 任务被取消，句柄随之丢弃，命令自动注销。
///
/// 名称已被别的注册占用时插件装配失败：那说明同一个命令被登记了两次，用户输入 `/goal` 时会执行
/// 另一份实现。
fn register_command(
    context: &PluginRunContext,
    service: Arc<GoalService>,
) -> Result<(), ExecutionPlansPluginError> {
    let Ok(registry) = context.service_snapshot::<SlashCommandRegistryService>() else {
        return Ok(());
    };
    let registration = registry
        .register(
            COMMAND_NAME,
            COMMAND_DESCRIPTION,
            &[],
            Arc::new(GoalCommand::new(service)),
        )
        .map_err(|_| ExecutionPlansPluginError::CommandRegistration)?;
    let cancellation = context.cancellation();
    context
        .spawn_task(async move {
            cancellation.cancelled().await;
            drop(registration);
        })
        .map_err(ResourceError::from)?;
    Ok(())
}

/// 在 HTTP 服务上登记目标接口。
///
/// HTTP 服务不在位时不登记，其余功能照常工作。
fn register_route(
    context: &PluginRunContext,
    service: Arc<GoalService>,
) -> Result<(), ExecutionPlansPluginError> {
    let Ok(http_server) =
        context.service_snapshot::<core_runtime_services::http_server::HttpServerService>()
    else {
        return Ok(());
    };
    let registrar = http_server
        .registrar_for(context)
        .map_err(|_| ExecutionPlansPluginError::RouteRegistration)?;
    http::register(context, &registrar, service)
        .map_err(|_| ExecutionPlansPluginError::RouteRegistration)
}

/// 装配 Workflow：任务槽与子代理槽都在位时才注册工具与 7 条路由。
async fn mount_workflow(
    context: &PluginRunContext,
    tool_runtime: &Arc<tool_execution_contracts::ToolRuntimeService>,
    scope: &tool_execution_contracts::ScopeKey,
    assembly: &WorkflowAssembly,
) -> Result<(), ExecutionPlansPluginError> {
    use task_jobs_contracts::services::TaskJobsService;

    use crate::workflow::admission::Quota;
    use crate::workflow::layout::WorkspaceLayout;
    use crate::workflow::service::WorkflowService;
    use crate::workflow::subagent_dispatch::SubagentDispatcher;
    use crate::workflow::task_registry::TaskJobsRegistrar;

    let Some(jobs) = optional::<TaskJobsService>(context) else {
        tracing::warn!("the task jobs service is absent; the workflow tool and routes are skipped");
        return Ok(());
    };
    let Some(subagent) = optional::<subagent_contracts::services::SubagentService>(context) else {
        tracing::warn!("the subagent service is absent; the workflow tool and routes are skipped");
        return Ok(());
    };
    let layout = WorkspaceLayout::new(&assembly.config_home, &assembly.project_root);
    let registrar = Arc::new(TaskJobsRegistrar::new(Arc::clone(jobs.registry())));
    let dispatcher = Arc::new(SubagentDispatcher::new(
        Arc::clone(&subagent.subagent),
        tokio::runtime::Handle::current(),
    ));
    let service = Arc::new(WorkflowService::new(
        layout.runs_root(),
        layout.discovery_roots(),
        registrar.clone(),
        registrar.clone(),
        dispatcher,
        Quota::default(),
        None,
    ));
    let registration = tools::register_workflow_tool(tool_runtime, scope, Arc::clone(&service))
        .map_err(|_| ExecutionPlansPluginError::ToolRegistration)?;
    if let Ok(http_server) =
        context.service_snapshot::<core_runtime_services::http_server::HttpServerService>()
    {
        let http_registrar = http_server
            .registrar_for(context)
            .map_err(|_| ExecutionPlansPluginError::RouteRegistration)?;
        crate::workflow::http::register(context, &http_registrar, Arc::clone(&service))
            .map_err(|_| ExecutionPlansPluginError::RouteRegistration)?;
    } else {
        tracing::warn!("the http server service is absent; the workflow routes are skipped");
    }
    let cancellation = context.cancellation();
    let runtime = Arc::clone(tool_runtime);
    context
        .spawn_task(async move {
            cancellation.cancelled().await;
            tools::retire_tools(&runtime, &[registration]).await;
        })
        .map_err(|error| ExecutionPlansPluginError::Resource(ResourceError::from(error)))?;
    Ok(())
}
