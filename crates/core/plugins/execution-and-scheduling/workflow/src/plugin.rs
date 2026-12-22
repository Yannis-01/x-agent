//! Workflow 的装配入口：由 execution-plans 插件在启动时调用。
//!
//! 任务槽与子代理槽都在位时才构造 [`WorkflowService`](api::service::WorkflowService)、
//! 注册 `Workflow` 工具并登记 7 条路由；任一端口缺席时只记 WARN 并整体跳过，不出现
//! "半开"入口。工具注册随插件代次退出而撤回。

use std::path::PathBuf;
use std::sync::Arc;

use context_management_contracts::session::{ParentType, service::SessionService};
use cordis_plugin_sdk::{PluginRunContext, ResourceError, Service};
use core_contracts::SessionId;
use tool_execution_contracts::{
    ScopeKey, ToolCatalog, ToolRegistration, ToolRegistrationOptions, ToolRegistrationOwner,
    ToolRuntimeService, ToolSourceId,
};

/// 装配失败的原因；调用方只做一次固定映射。
#[derive(Debug)]
pub enum WorkflowMountError {
    /// 工具运行时拒绝了 `Workflow` 工具。
    ToolRegistration,
    /// 路由登记失败。
    RouteRegistration,
    /// 代次任务登记失败。
    Resource,
    /// 工具可见性监听器登记失败。
    Visibility,
}

impl std::fmt::Display for WorkflowMountError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ToolRegistration => {
                formatter.write_str("the workflow tool could not be registered")
            }
            Self::RouteRegistration => {
                formatter.write_str("the workflow routes could not be registered")
            }
            Self::Resource => {
                formatter.write_str("the workflow cleanup task could not be registered")
            }
            Self::Visibility => {
                formatter.write_str("the workflow tool visibility could not be mounted")
            }
        }
    }
}

impl std::error::Error for WorkflowMountError {}

/// Workflow 的装配配置。
#[derive(Clone, Debug)]
pub struct WorkflowConfig {
    /// 用户级配置根（脚本与运行产物都在它下面）。
    pub config_home: PathBuf,
    /// 当前项目根（项目级脚本与产物净化键）。
    pub project_root: PathBuf,
}

/// 会话服务驱动的子代理判定端口。
struct SessionSubagentGuard {
    /// 会话服务。
    session: Arc<SessionService>,
}

impl crate::workflow::api::tool::SubagentGuard for SessionSubagentGuard {
    fn is_subagent<'a>(
        &'a self,
        session_id: &'a str,
    ) -> futures_util::future::BoxFuture<'a, Result<bool, String>> {
        Box::pin(async move {
            let session_id = SessionId::new(session_id);
            let response = self
                .session
                .api
                .get_session(&session_id)
                .await
                .map_err(|_| "session lookup failed".to_owned())?;
            Ok(matches!(
                response.info.parent_type,
                Some(ParentType::Parent)
            ))
        })
    }
}

/// 装配 Workflow：端口在位时注册工具与路由。
pub async fn mount(
    context: &PluginRunContext,
    tool_runtime: &Arc<ToolRuntimeService>,
    scope: &ScopeKey,
    config: &WorkflowConfig,
) -> Result<(), WorkflowMountError> {
    use subagent_contracts::services::SubagentService;
    use task_jobs_contracts::services::TaskJobsService;

    use crate::workflow::adapters::subagent_dispatch::SubagentDispatcher;
    use crate::workflow::adapters::task_registry::TaskJobsRegistrar;
    use crate::workflow::api::service::WorkflowService;
    use crate::workflow::execution::admission::Quota;
    use crate::workflow::layout::WorkspaceLayout;

    let Some(jobs) = optional::<TaskJobsService>(context) else {
        agent_telemetry::event!(
            Warn,
            "the task jobs service is absent; the workflow tool and routes are skipped",
        );
        tracing::warn!("the task jobs service is absent; the workflow tool and routes are skipped");
        return Ok(());
    };
    let Some(subagent) = optional::<SubagentService>(context) else {
        agent_telemetry::event!(
            Warn,
            "the subagent service is absent; the workflow tool and routes are skipped",
        );
        tracing::warn!("the subagent service is absent; the workflow tool and routes are skipped");
        return Ok(());
    };
    crate::workflow::api::tool::mount_visibility(context)
        .map_err(|_| WorkflowMountError::Visibility)?;
    let layout = WorkspaceLayout::new(&config.config_home, &config.project_root);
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
    let guard: Option<Arc<dyn crate::workflow::api::tool::SubagentGuard>> =
        optional::<SessionService>(context).map(|session| {
            Arc::new(SessionSubagentGuard { session })
                as Arc<dyn crate::workflow::api::tool::SubagentGuard>
        });
    let registration = register_tool(tool_runtime, scope, Arc::clone(&service), guard)?;
    if let Ok(http_server) =
        context.service_snapshot::<core_runtime_services::http_server::HttpServerService>()
    {
        let http_registrar = http_server
            .registrar_for(context)
            .map_err(|_| WorkflowMountError::RouteRegistration)?;
        crate::workflow::api::http::register(context, &http_registrar, Arc::clone(&service))
            .map_err(|_| WorkflowMountError::RouteRegistration)?;
    } else {
        agent_telemetry::event!(
            Warn,
            "the http server service is absent; the workflow routes are skipped",
        );
        tracing::warn!("the http server service is absent; the workflow routes are skipped");
    }
    let cancellation = context.cancellation();
    let runtime = Arc::clone(tool_runtime);
    context
        .spawn_task(async move {
            cancellation.cancelled().await;
            let _ = runtime.unregister(&registration);
            let _ = runtime.drain_registration(&registration).await;
        })
        .map_err(|_| WorkflowMountError::Resource)?;
    Ok(())
}

/// 把 `Workflow` 工具注册到根作用域，来源标识沿用所属插件的 ID。
fn register_tool(
    runtime: &ToolRuntimeService,
    scope: &ScopeKey,
    service: Arc<crate::workflow::api::service::WorkflowService>,
    guard: Option<Arc<dyn crate::workflow::api::tool::SubagentGuard>>,
) -> Result<ToolRegistration, WorkflowMountError> {
    let source =
        ToolSourceId::new(crate::PLUGIN_ID).map_err(|_| WorkflowMountError::ToolRegistration)?;
    let definition = crate::workflow::api::tool::definition_with_guard(service, guard)
        .map_err(|_| WorkflowMountError::ToolRegistration)?;
    let options = ToolRegistrationOptions::new(ToolRegistrationOwner::new(), source);
    runtime
        .register(scope, definition, options)
        .map_err(|_| WorkflowMountError::ToolRegistration)
}

/// 解析一个可选服务并钉住它的 `Arc`。
fn optional<S: Service>(context: &PluginRunContext) -> Option<Arc<S>> {
    context.get::<S>().ok().map(|reference| {
        reference
            .trace(context.context().clone())
            .original()
            .clone()
    })
}

/// 装配错误统一收成资源错误，供调用方映射。
impl From<ResourceError> for WorkflowMountError {
    fn from(_: ResourceError) -> Self {
        Self::Resource
    }
}
