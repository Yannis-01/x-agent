//! PR-7 一致性装配夹具：经公开插件类型挂载真实四端口＋AgentKernel。
//!
//! 与 PR-6 生产装配同序（RunStore→Policy→Tool→Model→kernel）；模型端口使用
//! PR-6 夹具的脚本化 ModelPort（真实 ModelPortAdapter＋脚本绑定）。仅供测试
//! 一致性驱动使用，不接入公开执行入口。
#![allow(dead_code)]
#![allow(unused_imports)]

#[path = "../../../bootstrap-runtime/tests/unit/service/agent_kernel/support.rs"]
pub mod fixtures;

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, atomic::AtomicUsize};
use std::time::Duration;

use agent_runtime_contracts::agent_kernel::{
    AgentKernelLoopFactoryService, AgentKernelModelPortService, AgentKernelPolicyService,
    AgentKernelRunStoreService, AgentKernelRuntimeService, AgentKernelToolPortService,
    ToolExecutionMode,
};
use codeagent_plugin_agent_kernel::{
    AgentKernelPlugin, PLUGIN_ID, SqliteRunStore, SqliteRunStorePlugin,
};
use codeagent_plugin_authorization_and_approval::{
    gateway::{CapabilityGateway, RiskLevel},
    kernel_policy::{KernelPolicyAssembly, KernelPolicyPlugin, MemoryApprovalLedger},
};
use codeagent_plugin_cac_llm::model_port::{AdapterOptions, ModelPortAdapter, ModelRuntimeBinder};
use codeagent_plugin_plugin_framework::BuiltinRuntime;
use codeagent_plugin_tool_runtime::{
    KernelToolPortConfig, KernelToolPortPlugin, ToolRuntimeLimits, ToolRuntimeProviderPlugin,
};
use cordis_rs::Service;
use core_contracts::agent_kernel::Digest;
use core_contracts::{CallContext, PluginId};
use model_access_contracts::inference::{
    AdapterCall, Chunk, ChunkStream, CodecHandle, CoreError, LlmRuntimeApi, ModelContextWindow,
    ModelInfo, ModelTargetOptions, PrepareCallOptions, PreparedCall, PreparedCallBackend,
    PreparedCompletion, ProtocolCodec, ProtocolProfile, RetryHint, RuntimeFuture,
};
use tool_execution_contracts::{ToolAuthority, ToolCatalog, ToolDefinition, ToolRuntimeService};

pub use fixtures::{text_round, tool_round};

/// 门控脚本模型：正文先曝光，Finish 前等待门控或取消。
///
/// 用于确定性地观测「活体 Run」：驱动停留在模型流中，abort 的取消信号
/// 经 AdapterCall.signal 到达流，收敛为 Cancelled 终态。
pub struct GatedModelPort {
    /// 物理发送计数。
    pub sends: Arc<AtomicUsize>,
    /// 放行 Finish 的门控。
    pub gate: Arc<tokio::sync::Notify>,
    rounds: Mutex<VecDeque<Vec<Chunk>>>,
}

struct GatedBinder(Arc<GatedModelPort>);

impl ModelRuntimeBinder for GatedBinder {
    fn bind<'a>(
        &'a self,
        _context: CallContext,
        _target: ModelTargetOptions,
    ) -> Result<Box<dyn LlmRuntimeApi + 'a>, CoreError> {
        Ok(Box::new(GatedRuntime(self.0.clone())))
    }
}

struct GatedRuntime(Arc<GatedModelPort>);

impl LlmRuntimeApi for GatedRuntime {
    fn prepare_call(
        &self,
        _options: Option<PrepareCallOptions>,
        _signal: Option<core_contracts::CancellationToken>,
    ) -> RuntimeFuture<'_, PreparedCall> {
        let state = self.0.clone();
        Box::pin(async move {
            Ok(PreparedCall::new(
                ModelInfo {
                    model: fixtures::model_ref(),
                    capabilities: Default::default(),
                },
                RetryHint {
                    max_attempts: std::num::NonZeroU32::MIN,
                },
                None,
                GatedBackend(state),
            ))
        })
    }

    fn model_context_window(
        &self,
        _target: Option<ModelTargetOptions>,
    ) -> RuntimeFuture<'_, ModelContextWindow> {
        Box::pin(async move {
            Ok(ModelContextWindow {
                model: fixtures::model_ref(),
                context_window: 8192,
                max_input_tokens: Some(6000),
                max_output_tokens: Some(2048),
            })
        })
    }

    fn register_codec(
        &self,
        _profile: ProtocolProfile,
        _codec: Arc<dyn ProtocolCodec>,
    ) -> Result<CodecHandle, CoreError> {
        Err(CoreError::Unavailable {
            code: "UNSUPPORTED",
        })
    }
}

struct GatedBackend(Arc<GatedModelPort>);

impl PreparedCallBackend for GatedBackend {
    fn stream(&self, input: AdapterCall) -> ChunkStream {
        self.0
            .sends
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let round = self
            .0
            .rounds
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .pop_front()
            .unwrap_or_default();
        let gate = self.0.gate.clone();
        let signal = input.signal;
        Box::pin(async_stream::stream! {
            let mut finish = None;
            for chunk in round {
                if matches!(chunk, Chunk::Finish(_)) {
                    finish = Some(chunk);
                } else {
                    yield chunk;
                }
            }
            tokio::select! {
                _ = gate.notified() => {
                    if let Some(chunk) = finish {
                        yield chunk;
                    }
                }
                _ = signal.cancelled() => {
                    yield Chunk::Finish(Err(model_access_contracts::inference::CallFailure::from(
                        core_contracts::ErrorCategory::Cancelled,
                    )));
                }
            }
        })
    }

    fn complete(&self, input: AdapterCall) -> PreparedCompletion<'_> {
        Box::pin(async move {
            use futures_util::StreamExt;
            let mut stream = self.stream(input);
            while let Some(chunk) = stream.next().await {
                if let Chunk::Finish(result) = chunk {
                    return result;
                }
            }
            Err(model_access_contracts::inference::CallFailure::from(
                core_contracts::ErrorCategory::Validation,
            ))
        })
    }
}

/// 构造门控脚本 ModelPort 服务（真实 ModelPortAdapter＋门控绑定）。
pub fn gated_model_port(
    round: Vec<Chunk>,
) -> (Arc<AgentKernelModelPortService>, Arc<GatedModelPort>) {
    gated_model_port_rounds(vec![round])
}

/// 多轮门控脚本 ModelPort：每轮正文先曝光，Finish 前等待门控或取消。
pub fn gated_model_port_rounds(
    rounds: Vec<Vec<Chunk>>,
) -> (Arc<AgentKernelModelPortService>, Arc<GatedModelPort>) {
    let state = Arc::new(GatedModelPort {
        sends: Arc::new(AtomicUsize::new(0)),
        gate: Arc::new(tokio::sync::Notify::new()),
        rounds: Mutex::new(rounds.into_iter().collect()),
    });
    let adapter = ModelPortAdapter::new(
        Arc::new(GatedBinder(state.clone())),
        AdapterOptions::default(),
    );
    let service = Arc::new(AgentKernelModelPortService {
        api: Box::new(adapter),
    });
    (service, state)
}

/// 一次一致性装配：真实端口＋内核代次＋脚本模型发送计数。
pub struct KernelAssembly {
    /// 内置宿主运行时。
    pub runtime: BuiltinRuntime,
    /// 物理发送计数器。
    pub sends: Arc<AtomicUsize>,
    /// 临时数据目录。
    pub db: fixtures::TempDb,
    /// Host-context registry shared with the kernel Cordis adapter.
    pub host_contexts: Arc<codeagent_plugin_agent_kernel::HostContextRegistry>,
    /// 固定目录摘要。
    pub catalog_digest: Digest,
    /// 装配期 RunStore 句柄（只读事实查询与镜像写入）。
    pub store: Arc<SqliteRunStore>,
    /// 内存审批真值。
    pub ledger: Arc<MemoryApprovalLedger>,
    /// 能力网关。
    pub gateway: Arc<Mutex<CapabilityGateway>>,
    /// 工具授权句柄。
    pub authority: Arc<ToolAuthority>,
    /// 计数工具的效果计数（与传入工具同序）。
    pub counters: Vec<Arc<AtomicUsize>>,
    /// 门控模型的放行门控（仅 gated_text 装配）。
    pub gate: Option<Arc<tokio::sync::Notify>>,
    mounted: Vec<PluginId>,
}

/// 挂载真实工具运行时（与 PR-6 一致性驱动器相同的最小观测配置）。
async fn mount_tool_runtime(
    runtime: &mut BuiltinRuntime,
) -> (Arc<ToolRuntimeService>, Arc<ToolAuthority>) {
    use codeagent_plugin_observability_service::{OperationRecordLimits, OperationRecordsHost};
    let authority = Arc::new(ToolAuthority::new());
    let n = |v| std::num::NonZeroUsize::new(v).expect("fixture limits are nonzero");
    let limits = OperationRecordLimits {
        max_operations: n(256),
        max_active: n(128),
        max_marks: n(32),
        max_query: n(256),
        max_storage_bytes: n(4 * 1024 * 1024),
    };
    let recorder = OperationRecordsHost::new(limits)
        .expect("fixture recorder")
        .recorder();
    let host = Arc::new(
        codeagent_plugin_tool_runtime::ToolRuntimeHost::new(
            Arc::clone(&authority),
            ToolRuntimeLimits::default(),
            tokio::runtime::Handle::current(),
            recorder,
        )
        .expect("fixture tool host"),
    );
    runtime
        .mount(
            PluginId::from(ToolRuntimeService::NAME),
            ToolRuntimeProviderPlugin,
            host,
        )
        .await
        .expect("mount tool runtime");
    let service = runtime
        .service::<ToolRuntimeService>()
        .expect("tool runtime service");
    (service, authority)
}

impl KernelAssembly {
    /// 纯文本装配：空工具目录，不接纳任何工具。
    pub async fn text_only(rounds: Vec<Vec<Chunk>>) -> Self {
        Self::with_tools(rounds, &[], RiskLevel::Low).await
    }

    /// 带固定工具目录的装配；risk 决定审批边界。
    pub async fn with_tools(
        rounds: Vec<Vec<Chunk>>,
        tools: &[(&str, tool_execution_contracts::ToolExecutionMode)],
        risk: RiskLevel,
    ) -> Self {
        let (model_service, sends) = fixtures::scripted_model_port(rounds);
        let mut definitions = Vec::new();
        let mut counters = Vec::new();
        for (name, mode) in tools {
            let counter = Arc::new(AtomicUsize::new(0));
            definitions.push((
                (*name).to_owned(),
                fixtures::counting_tool(name, counter.clone(), *mode),
                *mode,
            ));
            counters.push(counter);
        }
        Self::assemble(model_service, sends, definitions, counters, risk, None).await
    }

    /// 门控纯文本装配：驱动停留在模型流中，供活体取消与忙闲观测。
    pub async fn gated_text(round: Vec<Chunk>) -> Self {
        Self::gated_text_rounds(vec![round]).await
    }

    /// 多轮门控纯文本装配：第一轮供一致性证据，后续轮供活体收束观测。
    pub async fn gated_text_rounds(rounds: Vec<Vec<Chunk>>) -> Self {
        let (model_service, state) = gated_model_port_rounds(rounds);
        let sends = state.sends.clone();
        let gate = state.gate.clone();
        Self::assemble(
            model_service,
            sends,
            Vec::new(),
            Vec::new(),
            RiskLevel::Low,
            Some(gate),
        )
        .await
    }

    /// 自定义工具定义装配（PR-8 切流夹具：门控取消工具等）。
    ///
    /// 工具定义须与 counting_tool 同名/同描述/同 schema，使能力键与目录摘要
    /// 对齐；效果计数由调用方经定义内的计数器持有。
    pub async fn with_custom_tools(
        rounds: Vec<Vec<Chunk>>,
        tools: Vec<(
            &str,
            ToolDefinition,
            tool_execution_contracts::ToolExecutionMode,
        )>,
        risk: RiskLevel,
    ) -> Self {
        let (model_service, sends) = fixtures::scripted_model_port(rounds);
        let definitions = tools
            .into_iter()
            .map(|(name, definition, mode)| (name.to_owned(), definition, mode))
            .collect();
        Self::assemble(model_service, sends, definitions, Vec::new(), risk, None).await
    }

    async fn assemble(
        model_service: Arc<AgentKernelModelPortService>,
        sends: Arc<AtomicUsize>,
        tools: Vec<(
            String,
            ToolDefinition,
            tool_execution_contracts::ToolExecutionMode,
        )>,
        counters: Vec<Arc<AtomicUsize>>,
        risk: RiskLevel,
        gate: Option<Arc<tokio::sync::Notify>>,
    ) -> Self {
        let db = fixtures::temp_db();
        std::fs::create_dir_all(db.dir().join("db")).expect("fixture db dir");
        let mut runtime = BuiltinRuntime::new();
        let mut mounted = Vec::new();

        // 工具运行时（ToolPort 提供方的必需依赖）。
        let (tool_service, authority) = mount_tool_runtime(&mut runtime).await;
        mounted.push(PluginId::from(ToolRuntimeService::NAME));
        for (_name, definition, _mode) in &tools {
            tool_service
                .register(
                    &authority.root_scope(),
                    definition.clone(),
                    tool_execution_contracts::ToolRegistrationOptions::new(
                        tool_execution_contracts::ToolRegistrationOwner::new(),
                        tool_execution_contracts::ToolSourceId::new("fixture/source")
                            .expect("fixture source id"),
                    ),
                )
                .expect("register fixture tool");
        }

        // 脚本化 ModelPort 服务槽（真实 ModelPortAdapter＋脚本绑定）。
        runtime
            .mount(
                PluginId::from(AgentKernelModelPortService::NAME),
                fixtures::ScriptedModelPortPlugin,
                model_service,
            )
            .await
            .expect("mount scripted model port");
        mounted.push(PluginId::from(AgentKernelModelPortService::NAME));

        // RunStore 提供方。
        let store = Arc::new(
            SqliteRunStore::open(db.dir().join("db").join("agent-kernel.sqlite"))
                .expect("open fixture run store"),
        );
        runtime
            .mount(
                PluginId::from(AgentKernelRunStoreService::NAME),
                SqliteRunStorePlugin,
                Arc::clone(&store),
            )
            .await
            .expect("mount run store");
        mounted.push(PluginId::from(AgentKernelRunStoreService::NAME));

        // Policy 提供方：装配期授予同一 RunStore 句柄作为受限镜像写入。
        let names: Vec<&str> = tools.iter().map(|(name, _, _)| name.as_str()).collect();
        let mut capabilities = std::collections::BTreeMap::new();
        for name in &names {
            capabilities.insert(fixtures::capability_key(name), fixtures::capability(risk));
        }
        let ledger = Arc::new(MemoryApprovalLedger::new());
        let gateway = fixtures::gateway();
        runtime
            .mount(
                PluginId::from(AgentKernelPolicyService::NAME),
                KernelPolicyPlugin,
                KernelPolicyAssembly {
        approval_deadline: codeagent_plugin_authorization_and_approval::kernel_policy::ApprovalDeadlinePolicy::UntilCancelled,
                    gateway: gateway.clone(),
                    ledger: ledger.clone(),
                    writer: store.clone(),
                    tools: capabilities,

                    legacy_permission_tools: std::collections::BTreeSet::new(),
                    tool_verdict: None,
                },
            )
            .await
            .expect("mount policy");
        mounted.push(PluginId::from(AgentKernelPolicyService::NAME));

        // Tool 提供方：固定目录＋耐久回执。
        let views: Vec<_> = tools
            .iter()
            .map(|(name, _definition, mode)| {
                let kernel_mode = match mode {
                    tool_execution_contracts::ToolExecutionMode::Parallel => {
                        ToolExecutionMode::Concurrent
                    }
                    _ => ToolExecutionMode::Exclusive,
                };
                fixtures::view(name, kernel_mode)
            })
            .collect();
        let catalog_digest = codeagent_plugin_tool_runtime::FrozenCatalog::new(views.clone())
            .expect("fixture catalog")
            .digest;
        runtime
            .mount(
                PluginId::from(AgentKernelToolPortService::NAME),
                KernelToolPortPlugin,
                KernelToolPortConfig {
                    ownership: Default::default(),
                    hook_audit: fixtures::audit_pure(&names),
                    catalog: views,
                    receipt_path: db.receipt_path(),
                    context: fixtures::context_factory(authority.clone()),
                },
            )
            .await
            .expect("mount tool port");
        mounted.push(PluginId::from(AgentKernelToolPortService::NAME));

        // Production EventSink: required by the Cordis kernel adapter.
        runtime
            .mount(
                PluginId::from(codeagent_plugin_agent_kernel::AgentKernelEventSinkService::NAME),
                codeagent_plugin_agent_kernel::AgentKernelEventSinkPlugin,
                codeagent_plugin_agent_kernel::AgentKernelEventSinkConfig {
                    bus: fixtures::memory_event_bus(),
                    workspace: Some("ws-fixture".into()),
                    contexts: None,
                    tool_names: None,
                    silent_sessions: None,
                },
            )
            .await
            .expect("mount event sink");
        mounted.push(PluginId::from(
            codeagent_plugin_agent_kernel::AgentKernelEventSinkService::NAME,
        ));

        // AgentKernel：require 四端口。
        runtime
            .mount(PluginId::from(PLUGIN_ID), AgentKernelPlugin::new(), ())
            .await
            .expect("mount kernel");
        mounted.push(PluginId::from(PLUGIN_ID));

        // 等待内核代次发布执行服务。
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while runtime.service::<AgentKernelLoopFactoryService>().is_err() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "kernel did not activate"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        let host_contexts = runtime
            .service::<codeagent_plugin_agent_kernel::AgentKernelHostContextService>()
            .expect("kernel host contexts")
            .contexts
            .clone();

        Self {
            runtime,
            sends,
            db,
            host_contexts,
            catalog_digest,
            store,
            ledger,
            gateway,
            authority,
            counters,
            gate,
            mounted,
        }
    }

    /// 以冻结宿主事实构造宿主适配 facade。
    pub fn facade(
        &self,
        facts: core_bootstrap::host_adapter::HostBindingFacts,
    ) -> core_bootstrap::host_adapter::KernelHostAdapter {
        let factory = self
            .runtime
            .service::<AgentKernelLoopFactoryService>()
            .expect("loop factory service");
        let runtime = self
            .runtime
            .service::<AgentKernelRuntimeService>()
            .expect("runtime service");
        let store = self
            .runtime
            .service::<AgentKernelRunStoreService>()
            .expect("run store service");
        let bindings = core_bootstrap::host_adapter::BindingBuilder::new(facts)
            .expect("fixture binding facts");
        core_bootstrap::host_adapter::KernelHostAdapter::new(
            factory,
            runtime,
            Some(store),
            bindings,
        )
        .with_host_contexts(self.host_contexts.clone())
    }

    /// 按挂载逆序退役本装配。
    pub async fn retire(mut self) {
        for id in self.mounted.iter().rev() {
            self.runtime
                .unmount(id)
                .await
                .expect("retire fixture plugin");
        }
    }
}

/// 测试用冻结宿主事实：目录摘要来自装配，其余为受控标签摘要。
pub fn binding_facts(catalog_digest: Digest) -> core_bootstrap::host_adapter::HostBindingFacts {
    use core_contracts::agent_kernel::{DigestAlgorithm, RunLimits, SubjectRef};
    let label = |name: &str| {
        Digest::new(
            DigestAlgorithm::Sha256,
            codeagent_plugin_agent_kernel::digest::sha256_hex(name.as_bytes()),
        )
        .expect("fixture digest")
    };
    core_bootstrap::host_adapter::HostBindingFacts {
        subject: SubjectRef {
            subject_kind: "user".to_owned(),
            subject_id: "subject-pr7".into(),
        },
        tool_catalog_digest: catalog_digest,
        policy_generation: 1,
        policy_digest: label("policy"),
        permission_boundary_digest: label("boundary"),
        config_snapshot: serde_json::json!({"assembly": "pr7-consistency"}),
        default_limits: RunLimits {
            max_turns: Some(8),
            max_total_tokens: Some(100_000),
            total_time_ms: Some(60_000),
        },
    }
}
