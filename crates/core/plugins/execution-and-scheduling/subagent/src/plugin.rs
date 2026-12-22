//! `subagent` 的 Cordis 适配器。
//!
//! 适配层只声明上游依赖与生命周期；派发门控、执行形态、结果与恢复都在业务模块里。
//! Service 名不是插件身份：逻辑插件身份见 [`crate::DESCRIPTOR`]。
//!
//! # 装配顺序
//!
//! [`apply`](Plugin::apply) 固定按下列顺序执行，任何一步失败都不留下"半个装配"：
//!
//! 1. **取上游 `Arc`**：八个必需服务全部解析成功才开始（缺席即失败），可选服务缺席按能力降级。
//! 2. **造一次代次取消令牌**：门控台账、在途 activation 表与进度上报表共用它；代次退出时
//!    `cancel` 它，在途后台监控随之收场。
//! 2.1 **装配进度上报表**：`SubagentProgress` 持有"子会话 → 在途运行"的表，并在本代次挂两个全局
//!    监听器（工具调用完成、轮次结束），按轮把进度写进任务登记簿。监听器登记失败只记 WARN：
//!    进度是旁路能力，缺了它后台与继承型照样可派发。
//! 2.2 **挂权限结论改写监听**：后台与两种 fork 没有实时答复方，它们的 `Ask` 由改写监听改成拒绝
//!    （定义声明了 `permissionMode: bubble` 的除外）。策略不是旁路能力：登记失败让整代装配失败，
//!    此时工具还没有注册，返回错误不需要回滚外部注册面。
//! 3. **子代理各层 + 执行形态 + 任务运行时端口**：定义、门控、派发、三种执行形态、派发台账与
//!    后台监控台账；任务注册表是必需依赖，端口直接映射到真实登记簿。
//! 4. **发布服务槽**：`SubagentService` 与 `SubagentMetadataService`。
//! 5. **注册两个工具**：`Agent`（派发）与 `SendMessage`（给既有子代理投递消息）恒注册——
//!    子代理派发与消息是本插件的自身能力，不读任何特性开关。两份回执留着给清理用。
//! 6. **注册两条 REST**：子代理恢复的候选查询与批量恢复（见 [`crate::http`]）；路由按代次生效，
//!    代次退役即不可达，因此不需要额外的注销回执。
//! 7. **登记一个有序 defer**：注销工具 → 排空注册 → 取消并 join 在途后台监控。
//!
//! # 为什么取 `Arc` 而不是 `ServiceRef`
//!
//! 这些句柄要交给**长期存活**的层（执行器、台账、以及代次退出时才会跑到的清理闭包），
//! 它们的生命周期比一次调用长得多；`ServiceRef` 的租约按调用边界设计，装进层里会一直占着
//! provider 的资源，直到整代退出。宿主在 `apply` 里取一次 `Arc`，等价于"这一代钉住这份服务
//! 实例"，与本插件不支持 `apply` 后热重载的事实一致。
//!
//! # 不做的事
//!
//! - **不接团队编排**：团队档案、邮箱、成员生命周期与审批桥接都在 `agent_team` 插件；本插件
//!   与它没有任何依赖或运行时调用（2026-12-16 拆分裁决）。
//! - **不读特性开关**：`team.enabled` 只被 `agent_team` 读取；本插件不依赖
//!   `FeatureFlagSdk`。

use std::io;
use std::sync::Arc;

use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use context_management_contracts::session::service::SessionService;
use cordis_plugin_sdk::{Plugin, PluginRunContext, Service};
use core_runtime_services::http_server::HttpServerService;
use fs_contracts::FileSystemService;
use model_selection_contracts::services::ModelSelector;
use permission_contracts::SessionPermissionModeQueryService;
use subagent_contracts::ports::TaskRuntimePort;
use subagent_contracts::subagent::Subagent;
use subagent_contracts::{SubagentMetadataService, SubagentService, SubagentWorkspacePort};
use subagent_management_contracts::SubagentCatalogService;
use task_jobs_contracts::services::TaskJobsService;
use tool_execution_contracts::{
    ScopeKey, ToolCatalog, ToolDefinition, ToolRegistration, ToolRegistrationOptions,
    ToolRegistrationOwner, ToolRuntimeService, ToolSourceId,
};

use crate::admission;
use crate::http::{self, HttpServices};
use crate::ports::TaskJobsRuntime;
use crate::ports::session_worktree::SessionWorktreeWorkspace;
use crate::subagent::definition::DefinitionLayer;
use crate::subagent::dispatch::gate::DispatchGate;
use crate::subagent::result::ledger::LedgerStoreLayer;
use crate::subagent::{
    Activations, BackgroundExecution, DeliverTracking, DispatchLayer, ForkExecution,
    MetadataStoreLayer, RecoveryLayer, ResultLayer, SubagentCoordinator, SubagentPorts,
    SubagentProgress, SubagentResults, SyncExecution,
};
use crate::tools::{AGENT_TOOL, SEND_MESSAGE_TOOL, agent_tool, message_tool, tool_name, tool_source_id};

/// 代次清理的标签：每一代只登记这一个 defer。
const DEFER_LABEL: &str = "subagent";

/// 派发插件本体。
pub struct SubagentPlugin;

impl Plugin for SubagentPlugin {
    type Config = crate::SubagentConfig;
    type Input = crate::SubagentConfig;
    type PrepareError = io::Error;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        crate::PLUGIN_ID
    }

    /// 配置校验即准备：门控阈值必须非零。
    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        config.validate()?;
        Ok(config)
    }

    /// 上游依赖声明。
    ///
    /// 七个必需服务构成派发层的工作面：工具注册与执行、代理运行、会话、代理定义
    /// 目录、文件承载（派发台账与元数据落盘）、HTTP 服务器（两条 REST 的挂载点），以及任务注册表（后台任务的
    /// 登记与结算）。会话服务同时是继承型 fork 的分叉入口（`fork_session`）。其余是可选能力：
    /// 会话权限模式查询（定义未声明权限模式时继承调用方会话当前模式）、选模服务（定义里的
    /// 角色别名解析）、会话 worktree（请求隔离时的副本建立与收尾）。可选服务缺席时对应能力
    /// 降级或关闭，不阻塞装配：选模服务缺席时只有
    /// 声明了角色别名的派发被拒绝
    /// （[`subagent_contracts::SubagentError::ModelAliasUnresolved`]）；
    /// worktree 服务缺席时只有请求隔离的派发被拒绝。
    ///
    /// 任务注册表没有降级形态：宿主没有发布 `TaskJobsService` 时本代次停在 `Pending`、不进入
    /// `apply`，而不是装出一个"看起来能派发、其实不登记"的半成品。
    fn inject(&self, _input: &Self::Input) -> cordis_plugin_sdk::InjectSpec {
        cordis_plugin_sdk::InjectSpec::none()
            .require::<ToolRuntimeService>()
            .require::<AgentRuntimeService>()
            .require::<SessionService>()
            .require::<SubagentCatalogService>()
            .require::<FileSystemService>()
            .require::<HttpServerService>()
            .require::<TaskJobsService>()
            .optional::<SessionPermissionModeQueryService>()
            .optional::<permission_contracts::PermissionExemptToolsService>()
            .optional::<ModelSelector>()
            .optional::<context_management_contracts::session::service::SessionWorktreeService>()
    }

    /// 装配：发布两个服务槽、注册两个工具与两条 REST，并登记一个有序 defer。
    ///
    /// 七个必需服务缺席时返回 [`io::Error`] 且**不**发布任何东西；已经注册到工具运行时上的回执
    /// 会在返回错误之前注销，避免外部注册表留下无主的工具。
    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), io::Error> {
        // 1. 必需服务：任何一个缺席都直接失败，不进入下面的半装配路径。
        let tool_runtime = required::<ToolRuntimeService>(&context)?;
        let agent_runtime = required::<AgentRuntimeService>(&context)?;
        let session = required::<SessionService>(&context)?;
        let catalog = required::<SubagentCatalogService>(&context)?;
        let fs = required::<FileSystemService>(&context)?;
        // 任务注册表：没有降级形态——后台任务必须真的被登记，缺它就不装配。
        let task_jobs = required::<TaskJobsService>(&context)?;
        // 可选服务：缺席即降级。
        // 模式查询已接入子代理派发：定义未声明权限模式时继承调用方会话当前模式。
        let permission_query: Option<Arc<SessionPermissionModeQueryService>> =
            optional::<SessionPermissionModeQueryService>(&context);
        // 选模服务只在定义里出现角色别名时消费；缺席时别名按不可解析失败。
        let model_selection = optional::<ModelSelector>(&context);
        // 会话的 worktree 服务：在位时请求隔离的子代理真的在临时工作副本里运行；缺席时派发在
        // 任何会话动作之前按不可用拒绝，而不是静默退回共享工作目录。
        let session_worktree = optional::<
            context_management_contracts::session::service::SessionWorktreeService,
        >(&context);

        // 2. 一次代次的取消令牌：门控台账、在途 activation 表与关闭路径共用。
        let signal = core_contracts::CancellationToken::new();

        // 准入监听：本层实例的身份由本插件守护，Runtime 只做默认合并。
        //
        // 只注册一次：同一条准入 waterfall 上挂两个监听会让同一次输入被校验两遍。
        admission::register(&context)?;

        // 3. 子代理各层实现 + 执行形态 + 任务运行时端口。
        //
        // 注册表是必需依赖，端口直接映射到真实登记簿（后台能力恒打开）：后台子代理与继承型
        // fork 都登记真实任务。适配器来自公共 crate（`agent-task-jobs-adapter`），与
        // `agent_team` 插件共享同一份映射逻辑。
        let task_runtime: Arc<dyn TaskRuntimePort> =
            Arc::new(TaskJobsRuntime::new(task_jobs.registry().clone()));
        // 子代理进度上报：观察子会话的轮次与工具调用事件，按轮把这些事实翻译成任务登记簿的进度。
        // 监听器登记失败只记一条 WARN：进度是旁路能力，不能因此让整代装配失败。
        let progress = Arc::new(SubagentProgress::new(task_runtime.clone()));
        if crate::subagent::execution::task::progress::register(&context, Arc::clone(&progress))
            .is_err()
        {
            agent_telemetry::event!(
                Warn,
                "the subagent progress listeners could not be registered",
            );
            tracing::warn!(
                target: crate::LOG_TARGET,"the subagent progress listeners could not be registered");
        }
        // 2.2 权限结论改写：把无人值守运行里的 `Ask` 改成拒绝。表就是上面那一份——两种消费者共用
        //     同一个写入与删除时点。登记失败按装配失败处理：策略缺席时后台子代理可能永久停在一条
        //     无人答复的审批上；此时还没注册任何工具，返回错误不需要回滚外部注册面。
        crate::permission::register(&context, Arc::clone(&progress))?;
        // 隔离工作副本端口：有会话 worktree 服务就真的建副本，否则用不可用桩——请求隔离的派发
        // 因此在任何会话动作之前被拒绝，未请求隔离的派发不受影响。
        let workspace: Arc<dyn SubagentWorkspacePort> = match session_worktree {
            Some(service) => Arc::new(SessionWorktreeWorkspace::new(service)),
            None => Arc::new(subagent_contracts::DisabledWorkspace),
        };
        let gates = config.gates;
        let gate = Arc::new(DispatchGate::new(gates));
        let dispatch = DispatchLayer::new(gate.clone(), gates, task_runtime.is_available());
        // 跨重启派发台账：每个子代理一个文件，落在**父会话自己的会话目录**下、与子代理元数据和
        // 转录同一个 `subagents/` 目录（`agent-<id>.ledger.json`）。父会话的数据目录由会话服务
        // 回答（`SessionApi::get_session_data_dir`），本层只做路径运算之外的落盘；记录在终态写盘后
        // 从内存删除，读取时按需回读。
        let ledger_store = Arc::new(LedgerStoreLayer::new(
            fs.clone(),
            session.clone(),
            signal.clone(),
        ));
        // 元数据存储一份：三种执行形态在建出子会话之后、提交运行之前把派发元数据落到父会话的
        // `subagents/` 目录；结果层在子代理收场时读回同一份文件补终态。父会话的数据目录由会话
        // 服务回答（`SessionApi::get_session_data_dir`），本层只做路径运算之外的落盘。
        let metadata_store: Arc<dyn subagent_contracts::subagent::SubagentMetadataStore> = Arc::new(
            MetadataStoreLayer::new(fs.clone(), session.clone(), signal.clone()),
        );
        // 结果层一份：三种执行形态在 `run_agent` 返回后都要把 submission 标识写回同一份台账，
        // 协调器与恢复层读的也是它；终态回写也走它手里的同一份元数据存储，终态落盘走 ledger。
        let results: Arc<dyn SubagentResults> = Arc::new(ResultLayer::with_ledger(
            gate.clone(),
            ledger_store.clone(),
            metadata_store.clone(),
        ));
        // 在途 activation 表一份：受理后的后台/继承型运行由它等终态并结算；代次退出时在 defer 里
        // 取消并 join 它的监控任务。进度上报表与隔离工作副本端口也交给它：监控任务收场时删除
        // 这次运行的表项，并按有无未提交变更收尾工作副本。
        let activations = Arc::new(Activations::new(signal.clone()));
        let subagent: Arc<dyn Subagent> = Arc::new(SubagentCoordinator::new(SubagentPorts {
            definition: Arc::new(DefinitionLayer::new(
                catalog.as_ref().clone(),
                model_selection,
            )),
            dispatch: Arc::new(dispatch),
            sync: Arc::new(SyncExecution::new(
                agent_runtime.clone(),
                session.clone(),
                task_runtime.clone(),
                results.clone(),
                Arc::clone(&progress),
                metadata_store.clone(),
                Arc::clone(&workspace),
            )),
            background: Arc::new(BackgroundExecution::new(
                agent_runtime.clone(),
                session.clone(),
                task_runtime.clone(),
                results.clone(),
                activations.clone(),
                Arc::clone(&progress),
                metadata_store.clone(),
                Arc::clone(&workspace),
            )),
            // 继承型 fork：分叉父会话、写台账与元数据、登记任务。
            inherited: Arc::new(ForkExecution::tracked(
                agent_runtime.clone(),
                session.clone(),
                task_runtime.clone(),
                results.clone(),
                activations.clone(),
                Arc::clone(&progress),
                metadata_store.clone(),
                Arc::clone(&workspace),
            )),
            // 静默 fork：同一个分叉骨架，但不写 meta、不登记任务、不写派发台账。
            silent_fork: Arc::new(ForkExecution::silent(
                agent_runtime.clone(),
                session.clone(),
                results.clone(),
                activations.clone(),
                Arc::clone(&progress),
                Arc::clone(&workspace),
            )),
            results,
            // 唤醒轮次与后台派发共用同一份登记、跟踪与结算链路：任务端口、进度上报表、
            // 在途 activation 表与工作副本端口都在这里交给恢复层，投递受理的新一轮因此与
            // 首轮派发一样登记任务、写入轮次事件，并由同一张表收场结算。
            recovery: Arc::new(RecoveryLayer::with_ledger(
                gate,
                ledger_store,
                agent_runtime.clone(),
                session.clone(),
                metadata_store.clone(),
                Some(DeliverTracking {
                    activations: activations.clone(),
                    task_runtime: task_runtime.clone(),
                    progress: Arc::clone(&progress),
                    workspace: Arc::clone(&workspace),
                }),
            )),
            task_runtime: task_runtime.clone(),
            runtime: agent_runtime,
            parent_permission_mode: permission_query.map(|service| {
                service as Arc<dyn permission_contracts::QuerySessionPermissionMode>
            }),
        }));

        // 4. 发布服务槽：此后本代次对外可见。
        context
            .provide(Arc::new(SubagentService {
                subagent: subagent.clone(),
            }))
            .map_err(|_| io::Error::other("the subagent service could not be published"))?;
        // 元数据存储单独发布：只读消费方（`session.children`）不需要派发能力。
        context
            .provide(Arc::new(SubagentMetadataService {
                metadata_store: metadata_store.clone(),
            }))
            .map_err(|_| {
                io::Error::other("the subagent metadata service could not be published")
            })?;

        // 5. 注册两个工具。两者恒注册：派发与消息是本插件的自身能力，不读特性开关。
        let scope = config.tool_authority.root_scope();
        let source = tool_source_id()
            .map_err(|_| io::Error::other("the subagent tool source is invalid"))?;
        let mut registrations: Vec<ToolRegistration> = Vec::new();
        let agent = agent_tool::definition(subagent.clone())
            .map_err(|_| io::Error::other("the Agent tool definition is invalid"))?;
        register_tool(&tool_runtime, &scope, &source, agent, &mut registrations)?;
        let send_message = message_tool::send_message_definition(subagent.clone())
            .map_err(|_| io::Error::other("the SendMessage tool definition is invalid"))?;
        if let Err(error) = register_tool(
            &tool_runtime,
            &scope,
            &source,
            send_message,
            &mut registrations,
        ) {
            retire_tools(&tool_runtime, &registrations).await;
            return Err(error);
        }
        // 派发与投递是子代理域的自身能力，不访问用户文件：向权限插件登记豁免。
        // 登记表缺席时照常进入权限判断。豁免句柄随工具一起退役。
        let exempt_receipt = optional::<permission_contracts::PermissionExemptToolsService>(&context)
            .map(|registry| {
                permission_contracts::ManagePermissionExemptTools::register(
                    registry.as_ref(),
                    source.clone(),
                    Some(vec![tool_name(AGENT_TOOL), tool_name(SEND_MESSAGE_TOOL)]),
                )
            });

        // 6. 两条 REST：挂在 HTTP 服务器的本次代次上，代次退役即不可达（不需要注销回执）。
        //    失败时按工具注册的同一方式回滚：外部注册表不能留下"半个装配"。
        if let Err(error) = http::register(
            &context,
            &HttpServices {
                subagent: subagent.clone(),
            },
        ) {
            retire_tools(&tool_runtime, &registrations).await;
            return Err(error);
        }

        // 7. 一个有序 defer。各步彼此隔离：一步失败只记日志，后续步骤照常执行完。
        let cleanup_runtime = tool_runtime.clone();
        let cleanup_registrations = registrations.clone();
        let cleanup_background = activations;
        let cleanup_signal = signal;
        let cleanup_registry = optional::<permission_contracts::PermissionExemptToolsService>(&context);
        let deferred = context.defer(DEFER_LABEL, move || async move {
            // (0) 撤回权限豁免登记：工具即将注销，豁免不能比工具活得久。
            if let (Some(registry), Some(receipt)) = (cleanup_registry, exempt_receipt) {
                permission_contracts::ManagePermissionExemptTools::unregister(
                    registry.as_ref(),
                    &receipt,
                );
            }
            // (a) 注销两个工具：先撤注册面，新的调用不再被受理。
            for registration in &cleanup_registrations {
                if cleanup_runtime.unregister(registration).is_err() {
                    agent_telemetry::event!(
                        Warn,
                        "a subagent tool registration could not be withdrawn on dispose",
                    );
                    tracing::warn!(
                        target: crate::LOG_TARGET,
                        "a subagent tool registration could not be withdrawn on dispose"
                    );
                }
            }
            // (b) 排空各自的在途调用：注销只撤注册面，不等待已经受理的调用。
            for registration in &cleanup_registrations {
                if cleanup_runtime
                    .drain_registration(registration)
                    .await
                    .is_err()
                {
                    agent_telemetry::event!(
                        Warn,
                        "a subagent tool registration could not be drained on dispose",
                    );
                    tracing::warn!(
                        target: crate::LOG_TARGET,
                        "a subagent tool registration could not be drained on dispose"
                    );
                }
            }
            // (c) 代次令牌 → 在途 activation 表：取消在途等待，并 join 全部监控任务。
            //
            // join **没有超时**：已经受理的同步工具调用可能仍在跑，代次退出必须等它们真的结束。
            // 它不取消代次令牌——那是上面这一步的职责。
            cleanup_signal.cancel();
            cleanup_background.cancel_all();
            cleanup_background.drain().await;
            // 各步都已自行吞掉失败并记日志；整段以 `Ok` 收场，避免框架把"部分清理失败"升级为
            // 一次代次退出失败（那会掩盖已经完成的清理事实）。
            Ok::<(), io::Error>(())
        });
        if deferred.is_err() {
            retire_tools(&tool_runtime, &registrations).await;
            return Err(io::Error::other(
                "the subagent cleanup could not be registered",
            ));
        }
        Ok(())
    }
}

/// 解析一个必需服务并钉住它的 `Arc`；缺席时的错误文案固定，只带服务名。
fn required<S: Service>(context: &PluginRunContext) -> Result<Arc<S>, io::Error> {
    context
        .get::<S>()
        .map(|reference| {
            reference
                .trace(context.context().clone())
                .original()
                .clone()
        })
        .map_err(|_| io::Error::other(format!("the required {} service is not published", S::NAME)))
}

/// 解析一个可选服务；缺席返回 `None`（对应的能力降级或关闭）。
fn optional<S: Service>(context: &PluginRunContext) -> Option<Arc<S>> {
    context.get::<S>().ok().map(|reference| {
        reference
            .trace(context.context().clone())
            .original()
            .clone()
    })
}

/// 注册一个工具：每次注册用自己的 owner（回执互相独立）与同一个来源标识。
fn register_tool(
    runtime: &ToolRuntimeService,
    scope: &ScopeKey,
    source: &ToolSourceId,
    definition: ToolDefinition,
    registrations: &mut Vec<ToolRegistration>,
) -> Result<(), io::Error> {
    let options = ToolRegistrationOptions::new(ToolRegistrationOwner::new(), source.clone());
    let registration = runtime
        .register(scope, definition, options)
        .map_err(|_| io::Error::other("a subagent tool could not be registered"))?;
    registrations.push(registration);
    Ok(())
}

/// 回滚已经注册的工具：先注销、再逐个排空，与代次清理的顺序一致（裁决 88）。
///
/// 装配失败时工具运行时是外部的注册表，框架不会替我们撤掉这些登记；只注销不排空会留下"注册面
/// 已撤、在途调用还没结束"的窗口，因此这里按 defer 的同一顺序把两步都做完。失败只记固定告警：
/// 回滚是尽力而为的收尾，原始错误才是调用方要看的东西。
async fn retire_tools(runtime: &ToolRuntimeService, registrations: &[ToolRegistration]) {
    for registration in registrations {
        if runtime.unregister(registration).is_err() {
            agent_telemetry::event!(
                Warn,
                "a subagent tool registration could not be withdrawn after a failed assembly",
            );
            tracing::warn!(
                target: crate::LOG_TARGET,
                "a subagent tool registration could not be withdrawn after a failed assembly"
            );
        }
    }
    for registration in registrations {
        if runtime.drain_registration(registration).await.is_err() {
            agent_telemetry::event!(
                Warn,
                "a subagent tool registration could not be drained after a failed assembly",
            );
            tracing::warn!(
                target: crate::LOG_TARGET,
                "a subagent tool registration could not be drained after a failed assembly"
            );
        }
    }
}

mod factory;
pub use factory::{Activation, Factory};
