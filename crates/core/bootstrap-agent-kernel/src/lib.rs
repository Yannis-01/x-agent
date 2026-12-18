//! AgentKernel 宿主装配。
//!
//! 按依赖顺序装配四必需端口提供方（RunStore→Policy→Tool→Model），再装配
//! `agent_kernel`（require 四端口，fail-closed），最后确保内部 EventSink 接缝。
//! RunStore 提供方在装配期把同一具体 `Arc<SqliteRunStore>` 句柄作为受限
//! ExecutionGrantMirrorWriter 授予 Policy 适配器（不发布为通用写入口）。
//! 退役按挂载逆序撤销本装配引入的服务。

use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::Path,
    sync::{Arc, Mutex},
};

use agent_runtime_contracts::agent_kernel::{
    AgentKernelModelPortService, AgentKernelPolicyService, AgentKernelRunStoreService,
    AgentKernelToolPortService, ToolDefinitionView,
};
use codeagent_plugin_agent_kernel::{
    AgentKernelEventSinkConfig, AgentKernelEventSinkPlugin, AgentKernelEventSinkService,
    AgentKernelPlugin, HostContextRegistry, PLUGIN_ID, PublicationBus, SqliteRunStore,
    SqliteRunStorePlugin,
};
use codeagent_plugin_authorization_and_approval::{
    gateway::CapabilityGateway,
    kernel_policy::{
        ApprovalLedger, KernelPolicyAssembly, KernelPolicyPlugin, SqliteApprovalLedger,
        ToolCapability,
    },
};
use codeagent_plugin_cac_llm::ModelPortPlugin;
use codeagent_plugin_tool_runtime::{KernelToolPortConfig, KernelToolPortPlugin};
use context_management_contracts::ToolCatalogService;
use cordis_rs::{FiberState, Plugin, Service};
use core_contracts::{CallContext, ModelRef, PluginId, RequestId, SessionId, SubjectId, TraceId};
use tool_execution_contracts::{ToolAccessPolicy, ToolAuthority, ToolCallContext, ToolName};

pub mod approval_bridge;
pub mod cutover;
pub mod dual_read;
pub mod events;
pub mod host_adapter;
pub mod migration;
pub mod runtime_facade;
mod transcript_export;
mod transcript_history;

/// 并行装配开关：默认关闭。开启后 AgentKernel 代次并行 active，但不切流、
/// 不驱动公开执行；v2 仍是唯一权威。配置项不改写已固定 RunBinding，也不关闭
/// 提交门／屏障／审计摘要（adapters_and_migration.md 9）。
#[derive(Clone, Debug, Default)]
pub struct AgentKernelStartup {
    /// 是否在本代次并行装配 AgentKernel。默认 false。
    pub enabled: bool,
    /// PR-9 opt-in：kernel 背书 facade 替代 v2 提供同一 AgentRuntimeService 槽。
    /// 默认 false（v2 仍发布，v2 不退役）；仅在 enabled 时生效。启用后本代次
    /// 不挂载 v2 Runtime 插件，消费方经同槽无改码切到 kernel；公开协议不变。
    pub facade: bool,
}

impl AgentKernelStartup {
    /// facade 替代发布是否被请求（必须同时开启并行装配）。
    pub fn facade_requested(&self) -> bool {
        self.enabled && self.facade
    }
}

/// 装配 AgentKernel 所需的宿主能力。
///
/// 宿主在 runtime 侧以本地 newtype 实现本 trait；agent-kernel 不依赖具体宿主类型。
pub trait KernelHost {
    /// 挂载一个插件并返回其稳定后的状态。
    async fn mount<P: Plugin>(
        &mut self,
        id: PluginId,
        plugin: P,
        config: P::Config,
    ) -> io::Result<FiberState>;

    /// 挂载一个发布指定服务槽的插件。
    async fn mount_service<P: Plugin, S: Service>(
        &mut self,
        plugin: P,
        config: P::Config,
    ) -> io::Result<Arc<S>>;

    /// 读取当前代次已发布的服务。
    fn service<S: Service>(&self) -> io::Result<Arc<S>>;

    /// 返回插件稳定后的状态；插件不在册时返回 `None`。
    async fn settled_state(&self, id: &PluginId) -> io::Result<Option<FiberState>>;

    /// 退役插件；插件不在册时返回 `false`。
    async fn unmount(&mut self, id: &PluginId) -> io::Result<bool>;
}

/// 装配方可信输入：工具边界、权限能力边界、审批真值后端与可选 EventSink 接缝。
/// 网关与 RunStore 由装配方从宿主状态／数据目录派生，不在此重复传入。
#[derive(Clone)]
pub struct AgentKernelAssembly {
    /// ToolPort 提供方配置（固定目录、Hook 审计、耐久回执路径、可信上下文工厂）。
    tool: KernelToolPortConfig,
    /// PolicyService 的工具能力边界，按 tool_binding_digest hex 索引。
    capabilities: BTreeMap<String, ToolCapability>,
    /// Legacy tools whose kernel grant is scheduling-only; business permission
    /// remains in Tool Runtime Before → Ask → Guards.
    legacy_permission_tools: BTreeSet<String>,
    /// 审批真值后端（耐久或内存）。
    ledger: Arc<dyn ApprovalLedger>,
    /// 内部 EventSink 发布接缝；服务槽缺席时以此装配。None 时不另行装配。
    event_bus: Option<Arc<dyn PublicationBus>>,
    export_transcript: bool,
}

impl AgentKernelAssembly {
    /// 以装配方的可信输入构造装配说明。
    pub fn new(
        tool: KernelToolPortConfig,
        capabilities: BTreeMap<String, ToolCapability>,
        legacy_permission_tools: BTreeSet<String>,
        ledger: Arc<dyn ApprovalLedger>,
        event_bus: Option<Arc<dyn PublicationBus>>,
    ) -> Self {
        Self {
            tool,
            capabilities,
            legacy_permission_tools,
            ledger,
            event_bus,
            export_transcript: false,
        }
    }

    pub fn set_export_transcript(&mut self, enabled: bool) {
        self.export_transcript = enabled;
    }

    /// ToolPort 提供方的固定工具目录。
    pub fn tool_catalog(&self) -> &[ToolDefinitionView] {
        &self.tool.catalog
    }

    pub fn tool(&self) -> &codeagent_plugin_tool_runtime::KernelToolPortConfig {
        &self.tool
    }

    pub fn set_event_bus(&mut self, event_bus: Option<Arc<dyn PublicationBus>>) {
        self.event_bus = event_bus;
    }

    pub fn legacy_permission_tools(&self) -> &BTreeSet<String> {
        &self.legacy_permission_tools
    }

    pub fn tool_hook_audit(
        &self,
        tool: &tool_execution_contracts::ToolName,
    ) -> Option<&codeagent_plugin_tool_runtime::kernel_tool_port::ToolHookClassification> {
        self.tool.hook_audit.get(tool)
    }

    /// 由固定工具目录派生的 facade 绑定事实。
    pub fn facade_binding_facts(&self) -> io::Result<host_adapter::HostBindingFacts> {
        facade_binding_facts(&self.tool.catalog)
    }
}

/// 本装配引入的插件代次，按挂载顺序记录，退役时倒序撤销。
#[derive(Clone, Default)]
pub struct AgentKernelActivation {
    mounted: Vec<PluginId>,
}

impl AgentKernelActivation {
    /// 本装配是否引入了任何插件。
    pub fn is_empty(&self) -> bool {
        self.mounted.is_empty()
    }
}

/// 打开耐久 RunStore（装配期阻塞 IO 放到 blocking 线程）。
async fn open_run_store(path: &Path) -> io::Result<Arc<SqliteRunStore>> {
    let path = path.to_path_buf();
    let store = tokio::task::spawn_blocking(move || SqliteRunStore::open(path))
        .await
        .map_err(io::Error::other)?
        .map_err(io::Error::other)?;
    Ok(Arc::new(store))
}

/// 从已挂载的工具适配层取出登记表，做成权限服务可用的「权限结论查询」。
///
/// 找不到工具适配层时返回的查询一律给出「不可用」：此时这类工具不会被放行。
/// 做成权限服务可用的「工具权限结论查询」：按调用编号读取工具运行时在放行之前
/// 得出、并由工具适配层保管的结论。
///
/// 每次查询都取当前这一代适配层的登记表，而不是在创建时固定：服务重新装配后，
/// 结论会登记到新的登记表上。找不到登记表、或该调用尚无结论时按「不可用」处理，
/// 此时这类工具不会被放行。
fn verdict_lookup_from(
    ownership: Arc<Mutex<Option<Arc<codeagent_plugin_tool_runtime::ExecutionOwnerRegistry>>>>,
) -> codeagent_plugin_authorization_and_approval::kernel_policy::ToolVerdictLookup {
    use codeagent_plugin_authorization_and_approval::kernel_policy::ToolPermissionVerdict;
    use codeagent_plugin_tool_runtime::PermissionVerdict;

    Arc::new(move |run_id, call_id| {
        let Some(owners) = ownership.lock().ok().and_then(|owner| owner.clone()) else {
            return Ok(ToolPermissionVerdict::Unavailable);
        };
        let verdict = owners
            .verdict_of(run_id, call_id)?
            .unwrap_or(PermissionVerdict::Unavailable);
        Ok(match verdict {
            PermissionVerdict::Allow => ToolPermissionVerdict::Allow,
            PermissionVerdict::Ask { .. } => {
                let (session_id, tool_name) =
                    owners.presentation_of(run_id, call_id)?.ok_or_else(|| {
                        core_contracts::agent_kernel::KernelError::new(
                            core_contracts::agent_kernel::KernelErrorCode::PolicyUnavailable,
                            "approval presentation is unavailable",
                        )
                    })?;
                ToolPermissionVerdict::Ask {
                    session_id,
                    tool_name,
                }
            }
            PermissionVerdict::Deny { .. } | PermissionVerdict::Unavailable => {
                ToolPermissionVerdict::Deny
            }
            PermissionVerdict::Deferred { .. } => ToolPermissionVerdict::Deferred,
        })
    })
}

// Use the same immutable generation as the execution port. A missing host
// context must never expose an unrestricted catalog on recovery.
fn model_inputs(
    prompts: Option<Arc<context_management_contracts::context::service::ContextPromptService>>,
    catalog: Vec<ToolDefinitionView>,
    contexts: Arc<HostContextRegistry>,
) -> io::Result<codeagent_plugin_cac_llm::model_port::adapter::ModelInputsResolver> {
    use codeagent_plugin_agent_kernel::r#loop::LoopHostContexts;
    use codeagent_plugin_cac_llm::model_port::adapter::ModelInputs;
    use core_contracts::agent_kernel::{KernelError, KernelErrorCode};
    use core_contracts::structured_model::ToolSchema;
    let frozen = Arc::new(
        codeagent_plugin_tool_runtime::FrozenCatalog::new(catalog).map_err(io::Error::other)?,
    );
    Ok(Arc::new(move |request| {
        let prompts = prompts.clone();
        let frozen = frozen.clone();
        let host = contexts
            .context_for(&request.turn_id, &request.run_id)
            .filter(|h| h.run_id == request.run_id);
        Box::pin(async move {
            if request.context.tool_catalog_digest != frozen.digest {
                return Err(KernelError::new(
                    KernelErrorCode::BindingChanged,
                    "tool catalog changed",
                ));
            }
            let Some(host) = host else {
                return Ok(ModelInputs::default());
            };
            let policy = host.agent_context.presenter.tool_policy.as_ref();
            let tools: Vec<_> = frozen
                .tools
                .iter()
                .filter(|tool| {
                    policy.is_none_or(|policy| {
                        !policy.deny.contains(&tool.tool_name)
                            && policy
                                .allow
                                .as_ref()
                                .is_none_or(|allow| allow.contains(&tool.tool_name))
                    })
                })
                .map(|tool| ToolSchema {
                    name: tool.tool_name.clone(),
                    description: Some(tool.description.clone()),
                    input_schema: tool.input_schema.clone(),
                    cache_control: None,
                    allowed_callers: None,
                    defer_loading: None,
                    eager_input_streaming: None,
                    strict: None,
                })
                .collect();
            let agent = &host.agent_context;
            let mut inputs = ModelInputs {
                tools,
                ..Default::default()
            };
            inputs.metadata.agent_id = Some(agent.agent_id.as_str().to_owned());
            inputs.metadata.session_id = Some(host.session_id.as_str().to_owned());
            inputs.metadata.query_source = Some(
                if agent.parent_agent_id.is_some() {
                    "subagent"
                } else {
                    "main"
                }
                .into(),
            );
            inputs.max_output_tokens = agent
                .presenter
                .model
                .as_ref()
                .and_then(|model| model.max_tokens)
                .map(|limit| u32::try_from(limit).unwrap_or(u32::MAX));
            if let Some(prompts) = prompts {
                inputs.system = prompts
                    .api
                    .get_system_prompt(
                        &host.session_id,
                        context_management_contracts::context::PromptOpts {
                            session_id: host.session_id.clone(),
                            model: request.binding.resolved.clone(),
                        },
                    )
                    .await
                    .map_err(|_| {
                        KernelError::new(KernelErrorCode::NotReady, "system prompt unavailable")
                    })?;
            }
            if !agent.system_prompt.trim().is_empty()
                && !inputs.system.contains(&agent.system_prompt)
            {
                inputs.system.push(agent.system_prompt.clone());
            }
            Ok(inputs)
        })
    }))
}

/// 按依赖顺序装配 AgentKernel，返回供逆序退役的代次句柄。缺少任一必需端口时拒绝激活。
#[doc(hidden)]
pub async fn mount<H: KernelHost>(
    host: &mut H,
    gateway: Arc<Mutex<CapabilityGateway>>,
    data_dir: &Path,
    assembly: AgentKernelAssembly,
) -> io::Result<AgentKernelActivation> {
    let mut activation = AgentKernelActivation::default();
    let mount_plugin = |id: PluginId, activation: &mut AgentKernelActivation| {
        activation.mounted.push(id);
    };

    // 1) RunStore 提供方：装配方持有具体句柄，服务槽以共享包装发布。
    let store = open_run_store(&data_dir.join("db").join("agent-kernel.sqlite")).await?;
    let run_store_id = PluginId::from(AgentKernelRunStoreService::NAME);
    host.mount(
        run_store_id.clone(),
        SqliteRunStorePlugin,
        Arc::clone(&store),
    )
    .await?;
    mount_plugin(run_store_id, &mut activation);

    // 2) Tool 提供方：固定目录＋耐久回执，require ToolRuntimeService。
    //    先于 Policy 挂载：Policy 需要它的登记表来查询工具运行时在放行前得出的权限结论。
    let tool_id = PluginId::from(AgentKernelToolPortService::NAME);
    host.mount(tool_id.clone(), KernelToolPortPlugin, assembly.tool.clone())
        .await?;
    mount_plugin(tool_id, &mut activation);

    // 3) Policy 提供方：装配期把同一 RunStore 句柄作为受限 MirrorWriter 授予，
    //    并接上工具权限结论的查询：用户尚未确认时不得签发许可。
    let verdict_lookup = verdict_lookup_from(assembly.tool.ownership.clone());
    let policy_assembly = KernelPolicyAssembly {
        approval_deadline: codeagent_plugin_authorization_and_approval::kernel_policy::ApprovalDeadlinePolicy::UntilCancelled,
        gateway,
        ledger: Arc::clone(&assembly.ledger),
        writer: store.clone(),
        tools: assembly.capabilities.clone(),
        legacy_permission_tools: assembly.legacy_permission_tools.clone(),
        tool_verdict: Some(verdict_lookup),
    };
    let policy_id = PluginId::from(AgentKernelPolicyService::NAME);
    host.mount(policy_id.clone(), KernelPolicyPlugin, policy_assembly)
        .await?;
    mount_plugin(policy_id, &mut activation);

    let host_contexts = Arc::new(HostContextRegistry::default());
    // 4) Model 提供方：目录路由适配（无目录时拒绝模型调用）。一致性驱动器可预先
    //    发布脚本化 ModelPort 服务槽；此时不重复挂载目录提供方。
    if host.service::<AgentKernelModelPortService>().is_err() {
        let model_id = PluginId::from(AgentKernelModelPortService::NAME);
        let tools = model_inputs(
            host.service::<context_management_contracts::context::service::ContextPromptService>()
                .ok(),
            assembly.tool.catalog.clone(),
            host_contexts.clone(),
        )?;
        host.mount(model_id.clone(), ModelPortPlugin, Some(tools))
            .await?;
        mount_plugin(model_id, &mut activation);
    }

    // 5) 内部 EventSink 接缝：内核、facade 与 sink 共用同一份 Turn／Run→workspace
    //    登记簿。生产路径沿用已挂载的 SseEventBusService 发布接缝，并把登记簿注入
    //    sink，使业务事件按会话归属进入对应 workspace 流（缺口①）。
    // 发布接缝走作用域绑定的 cordis 事件路径：与统一信封同一条总线写线程。
    let scopes = host
        .service::<core_runtime_services::event_scopes::EventScopesService>()
        .ok()
        .map(|service| service.0.clone());
    let bus = assembly.event_bus.clone().or_else(|| {
        host.service::<codeagent_plugin_sdk_integration::sse_event_bus::SseEventBusService>()
            .ok()
            .and_then(|service| {
                scopes.clone().map(|scopes| {
                    Arc::new(crate::events::agent_kernel_sink::SsePublicationBus::new(
                        (*service).clone(),
                        scopes,
                    )) as Arc<dyn PublicationBus>
                })
            })
    });
    if let Some(bus) = bus {
        let sink_id = PluginId::from(AgentKernelEventSinkService::NAME);
        // 撤销启动期以 None workspace 装配的旧 sink，改以带解析器的代次替换。
        let _ = host.unmount(&sink_id).await?;
        host.mount(
            sink_id.clone(),
            AgentKernelEventSinkPlugin,
            AgentKernelEventSinkConfig {
                bus,
                workspace: None,
                contexts: Some(host_contexts.clone()),
                // 审批请求写明是哪个工具在请求执行：向当前这一代权限服务查询。
                tool_names: Some({
                    let ownership = assembly.tool.ownership.clone();
                    Arc::new(move |run_id: &str, call_id: &str| {
                        let owners = ownership.lock().ok()?.clone()?;
                        owners
                            .presentation_of(
                                &core_contracts::agent_kernel::RunId::new(run_id),
                                &core_contracts::agent_kernel::CallId::new(call_id),
                            )
                            .ok()?
                            .map(|(_, name)| name)
                    })
                }),
            },
        )
        .await?;
        mount_plugin(sink_id, &mut activation);
    }

    // 6) AgentKernel：require 四端口，未齐不激活（fail-closed）。注入共享登记簿。
    let kernel_id = PluginId::from(PLUGIN_ID);
    let mut kernel = AgentKernelPlugin::new().with_host_contexts(host_contexts);
    if assembly.export_transcript {
        let sessions = host
            .service::<context_management_contracts::session::service::SessionService>()
            .map_err(io::Error::other)?;
        kernel = kernel
            .with_context_assembler(Arc::new(transcript_history::TranscriptHistory::new(
                store.clone(),
                sessions.clone(),
            )))
            .with_committed_projection(Arc::new(transcript_export::TranscriptExporter::new(
                store, sessions,
            )));
    }
    host.mount(kernel_id.clone(), kernel, ()).await?;
    mount_plugin(kernel_id, &mut activation);
    Ok(activation)
}

/// 按挂载逆序撤销本装配引入的服务。
#[doc(hidden)]
pub async fn retire<H: KernelHost>(
    host: &mut H,
    activation: AgentKernelActivation,
) -> io::Result<()> {
    for id in activation.mounted.into_iter().rev() {
        host.unmount(&id)
            .await
            .map_err(|error| io::Error::other(format!("unmount {}: {error}", id.as_str())))?;
    }
    Ok(())
}

/// 生产最小并行装配输入：空工具目录（不接纳任何工具，v2 仍驱动全部真实工具），
/// 耐久审批真值，无额外 EventSink 接缝（沿用已装配的 SSE 服务槽）。
/// 工具上下文工厂 fail-closed：空目录不会进入准备，工厂永不被调用。
///
/// 仅在 `AgentKernelStartup::enabled` 为真（并行装配）时由装配方调用。
#[doc(hidden)]
pub fn minimal_assembly(data_dir: &Path) -> io::Result<AgentKernelAssembly> {
    use codeagent_plugin_tool_runtime::kernel_tool_port::{ToolContextFactory, ToolHookAudit};
    use core_contracts::agent_kernel::{KernelError, KernelErrorCode};
    // 审批台账与工具回执落在数据目录的 db 子目录下；存储组件打开数据库时不会
    // 创建上级目录，这里显式创建。
    let db_dir = data_dir.join("db");
    std::fs::create_dir_all(&db_dir)?;
    let ledger = SqliteApprovalLedger::open(db_dir.join("agent-kernel-approvals.sqlite"))
        .map_err(io::Error::other)?;
    let context: ToolContextFactory = Arc::new(|_request| {
        Err(KernelError::new(
            KernelErrorCode::NotReady,
            "kernel tool boundary is not bound in the minimal parallel assembly",
        ))
    });
    Ok(AgentKernelAssembly::new(
        KernelToolPortConfig {
            ownership: Default::default(),
            hook_audit: ToolHookAudit::new(),
            catalog: Vec::new(),
            receipt_path: db_dir.join("agent-kernel-receipts.sqlite"),
            context,
        },
        BTreeMap::new(),
        BTreeSet::new(),
        Arc::new(ledger),
        None,
    ))
}

/// PR-9 opt-in：以同一 AgentRuntimeService 槽发布 kernel 背书 facade。
///
/// 仅在 `AgentKernelStartup::facade_requested()` 为真时由装配方调用；默认
/// 路径仍由 mount_v2 发布 v2 Runtime（v2 不退役）。facade 提供方 require 内核
/// LoopFactory/Runtime 服务，内核未 active 时 fail-closed 不发布。
#[doc(hidden)]
pub async fn mount_runtime_facade<H: KernelHost>(
    host: &mut H,
    facts: host_adapter::HostBindingFacts,
    call_contexts: Arc<host_adapter::RunCallContexts>,
) -> io::Result<Arc<agent_runtime_contracts::services::AgentRuntimeService>> {
    use agent_runtime_contracts::agent_kernel::{
        AgentKernelLoopFactoryService, AgentKernelRuntimeService,
    };
    use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeApi;
    // 内核服务未发布（四端口未齐 fail-closed）时拒绝装配 facade。
    let factory = host
        .service::<AgentKernelLoopFactoryService>()
        .map_err(io::Error::other)?;
    let kernel_runtime = host
        .service::<AgentKernelRuntimeService>()
        .map_err(io::Error::other)?;
    let store = host.service::<AgentKernelRunStoreService>().ok();
    let bindings = host_adapter::BindingBuilder::new(facts).map_err(io::Error::other)?;
    let sessions = host
        .service::<context_management_contracts::session::service::SessionService>()
        .map_err(io::Error::other)?;
    let host_contexts = host
        .service::<codeagent_plugin_agent_kernel::AgentKernelHostContextService>()
        .map_err(io::Error::other)?;
    // 会话→工作区解析：复用宿主事件作用域登记簿（会话创建时已绑定 workspace），
    // 使内核业务事件按会话归属进入对应 workspace 流（缺口①）。
    let scopes = host
        .service::<core_runtime_services::event_scopes::EventScopesService>()
        .ok();
    let workspace_resolver: host_adapter::WorkspaceResolver = Arc::new(move |session_id| {
        scopes
            .as_ref()
            .and_then(|service| service.0.session(session_id.as_str()))
            .and_then(|binding| binding.origin().workspace.clone())
    });
    let adapter = Arc::new(
        host_adapter::KernelHostAdapter::with_call_contexts(
            factory,
            kernel_runtime,
            store,
            bindings,
            call_contexts,
        )
        .with_host_contexts(host_contexts.contexts.clone())
        .with_session_history(sessions)
        .with_workspace_resolver(workspace_resolver),
    );
    // 交互式语义来自进程启动方式（与 v2 Runtime 同源）：启动上下文服务缺席时
    // 按交互式处理，与 core_runtime_services::launch_mode 的缺省口径一致。
    let interactive = host
        .service::<core_runtime_services::LaunchContextService>()
        .map(|launch| launch.is_interactive())
        .unwrap_or(true);
    let facade = runtime_facade::KernelAgentRuntimeFacade::with_interactive(adapter, interactive);
    let facade = Arc::new(facade);
    let binder: Option<codeagent_plugin_agent_kernel::ContextBinder> = {
        let facade = Arc::clone(&facade);
        Some(Arc::new(
            move |ctx: &cordis_plugin_sdk::PluginRunContext| {
                // 领域事件接缝绑定一次；重绑代次时沿用同一注册表。
                facade.bind_context(ctx.clone());
            },
        ))
    };
    host.mount_service::<_, agent_runtime_contracts::services::AgentRuntimeService>(
        codeagent_plugin_agent_kernel::AgentRuntimeProviderPlugin,
        (facade as Arc<dyn AgentRuntimeApi>, binder),
    )
    .await
}

/// 工具调用的最长等待；与 v2 Loop 的 TOOL_DEADLINE 相同。
const TOOL_DEADLINE: std::time::Duration = std::time::Duration::from_secs(600);

/// 生产装配输入：以 Tool Runtime 当前注册的全部工具作为内核固定清单。
///
/// 与 v2 一致的边界：
///
/// - 清单来自 `ToolCatalogService`，即 v2 给模型下发工具清单的同一来源。这里
///   不针对某个代理实例（`agent` 传 `None`），返回会话级可见的全部工具；实例级
///   allow/deny 由工具运行时在调用时按该 Agent 登记的策略裁决。
/// - 清单里的每个工具都登记为“权限由工具运行时原有流程负责”（legacy permission
///   path）：内核只决定调用*何时*可以继续（一次性许可、不盲目重跑），
///   是否可以继续仍由工具运行时的 Before → Ask → Guards 决定，与 v2 相同。
///   未进入本清单的工具仍按未审计拒绝。
/// - 工具调用上下文按 run_id 从 [`host_adapter::RunCallContexts`] 取回；未登记的
///   Run 不构造任何工具调用（fail-closed）。
#[doc(hidden)]
pub fn real_assembly(
    data_dir: &Path,
    catalog: &ToolCatalogService,
    authority: Arc<ToolAuthority>,
    call_contexts: Arc<host_adapter::RunCallContexts>,
) -> io::Result<AgentKernelAssembly> {
    use agent_runtime_contracts::agent_kernel::{
        IdempotencyCapability, ReceiptCapability, ToolExecutionMode,
    };
    use codeagent_plugin_tool_runtime::kernel_tool_port::{ToolContextFactory, ToolHookAudit};
    use core_contracts::agent_kernel::{KernelError, KernelErrorCode};

    // 以宿主级身份读取运行时的全部工具（与 v2 下发给模型的清单同源）。
    let probe_session = SessionId::from("agent-kernel-catalog-probe");
    let model = ModelRef {
        provider_id: None,
        model_id: "catalog".to_owned(),
    };
    // 工具清单读取随契约改为异步（工具定义变换在派发后返回清单）；装配入口是同步函数，
    // 目录实现当前同步取数，这里阻塞等待其立即就绪的 Future。
    // TODO(contracts): 内核装配改成异步后去掉这个阻塞桥。
    let tools = futures_executor::block_on(catalog.api.list_tools(&probe_session, None, &model))
        .map_err(|error| {
            io::Error::other(format!("kernel tool catalog is unavailable: {error:?}"))
        })?;
    let mut audit = ToolHookAudit::new();
    let mut legacy_permission_tools = BTreeSet::new();
    let mut views = Vec::with_capacity(tools.len());
    for tool in tools {
        let name = ToolName::new(tool.name.clone())
            .map_err(|_| io::Error::other("kernel tool catalog has a non-canonical tool name"))?;
        audit = audit.legacy_permission_path(name);
        let binding = codeagent_plugin_tool_runtime::kernel_tool_port::digest::tool_binding_digest(
            &tool.name,
            tool.description.as_deref().unwrap_or_default(),
            &tool.input_schema,
        )
        .map_err(io::Error::other)?;
        legacy_permission_tools.insert(binding.value.clone());
        views.push(ToolDefinitionView {
            tool_name: tool.name,
            description: tool.description.unwrap_or_default(),
            input_schema: tool.input_schema,
            // 并发方式在准备阶段由工具运行时按注册信息决定；清单声明取独占，
            // 内核不据此放宽并发。
            execution_mode: ToolExecutionMode::Exclusive,
            idempotency: Some(IdempotencyCapability {
                key_required: false,
            }),
            receipt_query: Some(ReceiptCapability { queryable: true }),
        });
    }
    if views.is_empty() {
        return Err(io::Error::other(
            "kernel tool catalog is empty: no tool is registered with the tool runtime",
        ));
    }

    let context: ToolContextFactory = {
        let call_contexts = Arc::clone(&call_contexts);
        Arc::new(
            move |request: &agent_runtime_contracts::agent_kernel::PrepareToolCall| {
                let background = call_contexts
                    .get(&request.run_id)
                    .map_err(|_| {
                        KernelError::new(
                            KernelErrorCode::Internal,
                            "run call-context registry is unavailable",
                        )
                    })?
                    .ok_or_else(|| {
                        KernelError::new(
                            KernelErrorCode::NotReady,
                            "run has no registered tool call context",
                        )
                    })?;
                let caller = authority
                    .caller(
                        core_contracts::AgentId::new(background.agent_id.clone()),
                        background.session_id.clone(),
                        Vec::new(),
                    )
                    .map_err(|_| {
                        KernelError::new(
                            KernelErrorCode::InvalidInput,
                            "tool caller identity is invalid",
                        )
                    })?;
                // 实例级 allow/deny 与 v2 相同：缺省不设白名单，deny 覆盖 allow。
                let policy = background.tool_policy.clone().unwrap_or_default();
                let allow = policy.allow.map(|names| {
                    names
                        .into_iter()
                        .filter_map(|name| ToolName::new(name).ok())
                        .collect::<std::collections::BTreeSet<_>>()
                });
                let deny = policy
                    .deny
                    .into_iter()
                    .filter_map(|name| ToolName::new(name).ok())
                    .collect::<std::collections::BTreeSet<_>>();
                let access = ToolAccessPolicy::new(caller, authority.root_scope(), allow, deny)
                    .map_err(|_| {
                        KernelError::new(
                            KernelErrorCode::InvalidInput,
                            "tool access policy is invalid",
                        )
                    })?;
                let run_id = request.run_id.as_str().to_owned();
                let mut call_context = CallContext::new(
                    RequestId::new(run_id.clone()),
                    TraceId::new(run_id),
                    std::time::Instant::now() + TOOL_DEADLINE,
                    SubjectId::from(PLUGIN_ID),
                );
                call_context.session_id = Some(background.session_id.clone());
                call_context.turn_id = Some(request.turn_id.clone());
                call_context.allow_background = policy.allow_background.unwrap_or(true);
                ToolCallContext::new(call_context, access).map_err(|_| {
                    KernelError::new(
                        KernelErrorCode::InvalidInput,
                        "tool call context does not match its caller",
                    )
                })
            },
        )
    };

    // 审批台账与工具回执都落在数据目录的 db 子目录下；两个存储组件打开数据库时
    // 不会创建上级目录（与 plugin_state_init 相同），这里显式创建。
    let db_dir = data_dir.join("db");
    std::fs::create_dir_all(&db_dir)?;
    let ledger = SqliteApprovalLedger::open(db_dir.join("agent-kernel-approvals.sqlite"))
        .map_err(io::Error::other)?;
    let mut assembly = AgentKernelAssembly::new(
        KernelToolPortConfig {
            ownership: Default::default(),
            hook_audit: audit,
            catalog: views,
            receipt_path: db_dir.join("agent-kernel-receipts.sqlite"),
            context,
        },
        BTreeMap::new(),
        legacy_permission_tools,
        Arc::new(ledger),
        None,
    );
    assembly.set_export_transcript(true);
    Ok(assembly)
}

/// PR-9 生产最小 facade 绑定事实（候选，待契约冻结）：工具目录摘要来自
/// ToolPort 提供方的固定目录；策略/权限边界为受控标签摘要；缺省预算有界。
/// 真实主体/策略代次/选模解析接入留待切流裁决。
#[doc(hidden)]
pub fn facade_binding_facts(
    catalog: &[agent_runtime_contracts::agent_kernel::ToolDefinitionView],
) -> io::Result<host_adapter::HostBindingFacts> {
    use core_contracts::agent_kernel::{Digest, DigestAlgorithm, RunLimits, SubjectRef};
    let frozen = codeagent_plugin_tool_runtime::FrozenCatalog::new(catalog.to_vec())
        .map_err(io::Error::other)?;
    let label = |name: &str| {
        Digest::new(
            DigestAlgorithm::Sha256,
            codeagent_plugin_agent_kernel::digest::sha256_hex(name.as_bytes()),
        )
        .map_err(io::Error::other)
    };
    Ok(host_adapter::HostBindingFacts {
        subject: SubjectRef {
            subject_kind: "user".to_owned(),
            subject_id: "host-local".into(),
        },
        tool_catalog_digest: frozen.digest,
        policy_generation: 1,
        policy_digest: label("policy")?,
        permission_boundary_digest: label("boundary")?,
        config_snapshot: serde_json::json!({ "assembly": "pr9-runtime-facade" }),
        default_limits: RunLimits {
            // Keep a finite loop bound. Waiting for a person or a child agent
            // must not exhaust an unrelated one-minute sample budget.
            max_turns: Some(64),
            max_total_tokens: None,
            total_time_ms: None,
        },
    })
}
