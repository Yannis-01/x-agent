//! AgentKernel 并行装配（PR-6，adapters_and_migration.md 4.1/5、conformance AC-01/18）。
//!
//! 按依赖顺序装配四必需端口提供方（RunStore→Policy→Tool→Model），再装配
//! `agent_kernel`（require 四端口，fail-closed），最后确保内部 EventSink 接缝。
//! v2 仍是唯一权威：本装配只让 AgentKernel 代次并行 active，不驱动公开执行，
//! 不修改 mount_v2／session-controller／headless 的公开入口，也不切流。
//!
//! RunStore 提供方在装配期把同一具体 `Arc<SqliteRunStore>` 句柄作为受限
//! ExecutionGrantMirrorWriter 授予 Policy 适配器（不发布为通用写入口）。
//! 退役按挂载逆序撤销本装配引入的服务。

use std::{collections::BTreeMap, io, path::Path, sync::{Arc, Mutex}};

use agent_runtime_contracts::agent_kernel::{
    AgentKernelModelPortService, AgentKernelPolicyService, AgentKernelRunStoreService,
    AgentKernelToolPortService,
};
use codeagent_plugin_agent_kernel::{
    AgentKernelEventSinkConfig, AgentKernelEventSinkPlugin, AgentKernelEventSinkService,
    AgentKernelPlugin, PLUGIN_ID, PublicationBus, SqliteRunStore, SqliteRunStorePlugin,
};
use codeagent_plugin_authorization_and_approval::{
    gateway::CapabilityGateway,
    kernel_policy::{
        ApprovalLedger, KernelPolicyAssembly, KernelPolicyPlugin, SqliteApprovalLedger, ToolCapability,
    },
};
use codeagent_plugin_cac_llm::ModelPortPlugin;
use codeagent_plugin_tool_runtime::{KernelToolPortConfig, KernelToolPortPlugin};
use cordis_rs::{FiberState, Service};
use core_contracts::PluginId;

use super::builtin_runtime::BuiltinRuntime;

pub mod cutover;
pub mod dual_read;
pub mod host_adapter;
pub mod migration;
pub mod runtime_facade;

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

/// 装配方可信输入：工具边界、权限能力边界、审批真值后端与可选 EventSink 接缝。
/// 网关与 RunStore 由装配方从宿主状态／数据目录派生，不在此重复传入。
#[derive(Clone)]
pub(crate) struct AgentKernelAssembly {
    /// ToolPort 提供方配置（固定目录、Hook 审计、耐久回执路径、可信上下文工厂）。
    pub tool: KernelToolPortConfig,
    /// PolicyService 的工具能力边界，按 tool_binding_digest hex 索引。
    pub capabilities: BTreeMap<String, ToolCapability>,
    /// 审批真值后端（耐久或内存）。
    pub ledger: Arc<dyn ApprovalLedger>,
    /// 内部 EventSink 发布接缝；服务槽缺席时以此装配。None 时不另行装配。
    pub event_bus: Option<Arc<dyn PublicationBus>>,
}

/// 本装配引入的插件代次，按挂载顺序记录，退役时倒序撤销。
#[derive(Clone, Default)]
pub(crate) struct AgentKernelActivation {
    mounted: Vec<PluginId>,
}

impl AgentKernelActivation {
    /// 本装配是否引入了任何插件。
    #[allow(dead_code)]
    pub(crate) fn is_empty(&self) -> bool {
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

/// 按依赖顺序并行装配 AgentKernel 代次。四端口未齐时内核 fail-closed 不激活，
/// 不影响 v2 权威执行。返回本装配的代次句柄供逆序退役。
pub(crate) async fn mount(
    runtime: &mut BuiltinRuntime,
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
    runtime
        .mount(run_store_id.clone(), SqliteRunStorePlugin, Arc::clone(&store))
        .await?;
    mount_plugin(run_store_id, &mut activation);

    // 2) Policy 提供方：装配期把同一 RunStore 句柄作为受限 MirrorWriter 授予。
    let policy_assembly = KernelPolicyAssembly {
        gateway,
        ledger: Arc::clone(&assembly.ledger),
        writer: store.clone(),
        tools: assembly.capabilities.clone(),
    };
    let policy_id = PluginId::from(AgentKernelPolicyService::NAME);
    runtime
        .mount(policy_id.clone(), KernelPolicyPlugin, policy_assembly)
        .await?;
    mount_plugin(policy_id, &mut activation);

    // 3) Tool 提供方：固定目录＋耐久回执，require ToolRuntimeService。
    let tool_id = PluginId::from(AgentKernelToolPortService::NAME);
    runtime
        .mount(tool_id.clone(), KernelToolPortPlugin, assembly.tool.clone())
        .await?;
    mount_plugin(tool_id, &mut activation);

    // 4) Model 提供方：目录路由适配（require LlmRuntime）。一致性驱动器可预先
    //    发布脚本化 ModelPort 服务槽；此时不重复挂载目录提供方。
    if runtime.service::<AgentKernelModelPortService>().is_err() {
        let model_id = PluginId::from(AgentKernelModelPortService::NAME);
        runtime.mount(model_id.clone(), ModelPortPlugin, ()).await?;
        mount_plugin(model_id, &mut activation);
    }

    // 5) 内部 EventSink 接缝：服务槽缺席且装配方提供发布接缝时装配。
    if runtime.service::<AgentKernelEventSinkService>().is_err()
        && let Some(bus) = assembly.event_bus.clone()
    {
        let sink_id = PluginId::from(AgentKernelEventSinkService::NAME);
        runtime
            .mount(
                sink_id.clone(),
                AgentKernelEventSinkPlugin,
                AgentKernelEventSinkConfig { bus, workspace: None },
            )
            .await?;
        mount_plugin(sink_id, &mut activation);
    }

    // 6) AgentKernel：require 四端口，未齐不激活（fail-closed）。
    let kernel_id = PluginId::from(PLUGIN_ID);
    runtime
        .mount(kernel_id.clone(), AgentKernelPlugin::new(), ())
        .await?;
    mount_plugin(kernel_id, &mut activation);
    Ok(activation)
}

/// 内核代次是否已 active（四端口齐备）。供宿主观测，不驱动公开执行。
pub(crate) async fn is_active(runtime: &BuiltinRuntime) -> io::Result<bool> {
    Ok(runtime.settled_state(&PluginId::from(PLUGIN_ID)).await? == Some(FiberState::Active))
}

/// 按挂载逆序撤销本装配引入的服务。
pub(crate) async fn retire(
    runtime: &mut BuiltinRuntime,
    activation: AgentKernelActivation,
) -> io::Result<()> {
    for id in activation.mounted.into_iter().rev() {
        runtime
            .unmount(&id)
            .await
            .map_err(|error| io::Error::other(format!("unmount {}: {error}", id.as_str())))?;
    }
    Ok(())
}

/// 生产最小并行装配输入：空工具目录（不接纳任何工具，v2 仍驱动全部真实工具），
/// 耐久审批真值，无额外 EventSink 接缝（沿用 PR-5 已装配的 SSE 服务槽）。
/// 工具上下文工厂 fail-closed：空目录不会进入准备，工厂永不被调用。
pub(crate) fn minimal_assembly(data_dir: &Path) -> io::Result<AgentKernelAssembly> {
    use codeagent_plugin_tool_runtime::kernel_tool_port::{ToolHookAudit, ToolContextFactory};
    use core_contracts::agent_kernel::{KernelError, KernelErrorCode};
    let ledger = SqliteApprovalLedger::open(data_dir.join("db").join("agent-kernel-approvals.sqlite"))
        .map_err(io::Error::other)?;
    let context: ToolContextFactory = Arc::new(|_request| {
        Err(KernelError::new(
            KernelErrorCode::NotReady,
            "kernel tool boundary is not bound in the minimal parallel assembly",
        ))
    });
    Ok(AgentKernelAssembly {
        tool: KernelToolPortConfig {
            hook_audit: ToolHookAudit::new(),
            catalog: Vec::new(),
            receipt_path: data_dir.join("db").join("agent-kernel-receipts.sqlite"),
            context,
        },
        capabilities: BTreeMap::new(),
        ledger: Arc::new(ledger),
        event_bus: None,
    })
}

/// PR-9 opt-in：以同一 AgentRuntimeService 槽发布 kernel 背书 facade。
///
/// 仅在 `AgentKernelStartup::facade_requested()` 为真时由装配方调用；默认
/// 路径仍由 mount_v2 发布 v2 Runtime（v2 不退役）。facade 提供方 require 内核
/// LoopFactory/Runtime 服务，内核未 active 时 fail-closed 不发布。
pub(crate) async fn mount_runtime_facade(
    runtime: &mut BuiltinRuntime,
    facts: host_adapter::HostBindingFacts,
) -> io::Result<Arc<agent_runtime_contracts::services::AgentRuntimeService>> {
    use agent_runtime_contracts::agent_kernel::{
        AgentKernelLoopFactoryService, AgentKernelRuntimeService,
    };
    use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeApi;
    // 内核服务未发布（四端口未齐 fail-closed）时拒绝装配 facade。
    let factory = runtime
        .service::<AgentKernelLoopFactoryService>()
        .map_err(io::Error::other)?;
    let kernel_runtime = runtime
        .service::<AgentKernelRuntimeService>()
        .map_err(io::Error::other)?;
    let store = runtime.service::<AgentKernelRunStoreService>().ok();
    let bindings = host_adapter::BindingBuilder::new(facts).map_err(io::Error::other)?;
    let adapter = Arc::new(host_adapter::KernelHostAdapter::new(
        factory,
        kernel_runtime,
        store,
        bindings,
    ));
    // 交互式语义来自进程启动方式（与 v2 Runtime 同源）：启动上下文服务缺席时
    // 按交互式处理，与 core_runtime_services::launch_mode 的缺省口径一致。
    let interactive = runtime
        .service::<core_runtime_services::LaunchContextService>()
        .map(|launch| launch.is_interactive())
        .unwrap_or(true);
    let facade = runtime_facade::KernelAgentRuntimeFacade::with_interactive(adapter, interactive);
    runtime
        .mount_service::<_, agent_runtime_contracts::services::AgentRuntimeService>(
            codeagent_plugin_agent_kernel::AgentRuntimeProviderPlugin,
            Arc::new(facade) as Arc<dyn AgentRuntimeApi>,
        )
        .await
}

/// PR-9 生产最小 facade 绑定事实（候选，待契约冻结）：工具目录摘要来自
/// ToolPort 提供方的固定目录；策略/权限边界为受控标签摘要；缺省预算有界。
/// 真实主体/策略代次/选模解析接入留待切流裁决。
pub(crate) fn facade_binding_facts(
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
            max_turns: Some(8),
            max_total_tokens: Some(100_000),
            total_time_ms: Some(60_000),
        },
    })
}

#[cfg(test)]
#[path = "../../tests/unit/service/agent_kernel/tests.rs"]
mod tests;
