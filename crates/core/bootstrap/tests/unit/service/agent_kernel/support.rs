//! PR-6 一致性驱动器夹具：真实四端口适配＋脚本模型，经 kernel 真实端口驱动黄金 Run。
//!
//! 脚本模型以 cac-llm 的真实 ModelPortAdapter 包装一个脚本化 ModelRuntimeBinder
//! （零出站准备、一次性分发、流归一化），发布为 agent_kernel.model_port.v1。
//! 工具／权限／存储均使用真实适配插件，由 bootstrap mount_agent_kernel 装配。
#![allow(dead_code)]

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use agent_runtime_contracts::agent_kernel::{
    AgentKernelModelPortService, HistoryQuery, IdempotencyCapability, ReceiptCapability, RunState,
    RunTerminal, StartRunRequest, ToolDefinitionView, ToolExecutionMode,
};
use codeagent_plugin_agent_kernel::{MemoryEventSink, SqliteRunStore};
use codeagent_plugin_authorization_and_approval::{
    gateway::{CapabilityGateway, RiskLevel},
    kernel_policy::{
        KernelPolicyAdapter, KernelPolicyAssembly, MemoryApprovalLedger, ToolCapability,
    },
};
use codeagent_plugin_cac_llm::model_port::{AdapterOptions, ModelPortAdapter, ModelRuntimeBinder};
use codeagent_plugin_tool_runtime::kernel_tool_port::{
    ToolContextFactory, ToolHookAudit, ToolHookClassification, digest,
};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Service};
use core_contracts::{
    CallContext, ModelRef, ModelUsage, TurnId,
    agent_kernel::{
        CallId, Digest, DigestAlgorithm, FactEnvelope, FactKind, OperationId, RunBinding, RunId,
        RunLimits, SubjectRef,
    },
};
use model_access_contracts::inference::{
    AdapterCall, Chunk, ChunkStream, CodecHandle, ContentBlock, CoreError, LlmRuntimeApi,
    ModelContextWindow, ModelInfo, ModelReply, ModelTargetOptions, PrepareCallOptions,
    PreparedCall, PreparedCallBackend, PreparedCompletion, ProtocolCodec, ProtocolProfile,
    RetryHint, RuntimeFuture, StopReason,
};
use serde_json::{Value, json};
use tool_execution_contracts::{
    ToolAuthority, ToolCallContext, ToolDefinition, ToolExecutionMode as RuntimeMode, ToolExecutor,
    ToolName, ToolRuntimeService,
};

pub const PROVIDER_ID: &str = "script";
pub const MODEL_ID: &str = "script-model";
pub const USAGE: ModelUsage = ModelUsage {
    input_tokens: 7,
    output_tokens: 3,
    cached_input_tokens: 0,
    cost_micros: 0,
};

pub fn model_ref() -> ModelRef {
    ModelRef {
        provider_id: Some(PROVIDER_ID.into()),
        model_id: MODEL_ID.into(),
    }
}

pub fn test_digest(label: &str) -> Digest {
    Digest::new(
        DigestAlgorithm::Sha256,
        digest::sha256_hex(label.as_bytes()),
    )
    .unwrap()
}

// ---- 脚本模型 ----

/// 一轮脚本化模型回复的标准分块。
pub fn text_round(text: &str) -> Vec<Chunk> {
    let block = ContentBlock::Text {
        text: text.to_owned(),
        citations: None,
        cache_control: None,
    };
    vec![
        Chunk::BlockCompleted {
            block_index: 0,
            block: block.clone(),
        },
        Chunk::Usage(USAGE),
        Chunk::Finish(Ok(ModelReply {
            message_id: None,
            content: vec![block],
            usage: USAGE,
            finish: StopReason::EndTurn,
        })),
    ]
}

/// 携带工具意图的一轮回复：正文先于工具副作用，意图进入完整回复。
pub fn tool_round(text: &str, calls: &[(&str, &str, Value)]) -> Vec<Chunk> {
    let mut content = vec![ContentBlock::Text {
        text: text.to_owned(),
        citations: None,
        cache_control: None,
    }];
    let mut chunks = vec![Chunk::BlockCompleted {
        block_index: 0,
        block: content[0].clone(),
    }];
    for (index, (id, name, input)) in calls.iter().enumerate() {
        let block = ContentBlock::ToolUse {
            id: (*id).to_owned(),
            name: (*name).to_owned(),
            input: input.clone(),
            caller: None,
            cache_control: None,
        };
        content.push(block.clone());
        chunks.push(Chunk::BlockCompleted {
            block_index: (index + 1) as u32,
            block,
        });
    }
    chunks.push(Chunk::Usage(USAGE));
    chunks.push(Chunk::Finish(Ok(ModelReply {
        message_id: None,
        content,
        usage: USAGE,
        finish: StopReason::ToolUse,
    })));
    chunks
}

pub type ModelObserver = Arc<dyn Fn(&AdapterCall) + Send + Sync>;

struct ScriptedState {
    rounds: Mutex<VecDeque<Vec<Chunk>>>,
    sends: Arc<AtomicUsize>,
    observe: Option<ModelObserver>,
}

/// 脚本化路由绑定：每次准备弹出下一轮脚本，零出站准备。
pub struct ScriptedBinder(Arc<ScriptedState>);

impl ModelRuntimeBinder for ScriptedBinder {
    fn bind<'a>(
        &'a self,
        _context: CallContext,
        _target: ModelTargetOptions,
    ) -> Result<Box<dyn LlmRuntimeApi + 'a>, CoreError> {
        Ok(Box::new(ScriptedRuntime(self.0.clone())))
    }
}

struct ScriptedRuntime(Arc<ScriptedState>);

impl LlmRuntimeApi for ScriptedRuntime {
    fn prepare_call(
        &self,
        _options: Option<PrepareCallOptions>,
        _signal: Option<core_contracts::CancellationToken>,
    ) -> RuntimeFuture<'_, PreparedCall> {
        let state = self.0.clone();
        Box::pin(async move {
            let round = state
                .rounds
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .pop_front()
                .unwrap_or_else(|| text_round(""));
            Ok(PreparedCall::new(
                ModelInfo {
                    model: model_ref(),
                    capabilities: Default::default(),
                },
                RetryHint {
                    max_attempts: std::num::NonZeroU32::MIN,
                },
                None,
                ScriptedBackend {
                    state,
                    round: Mutex::new(Some(round)),
                },
            ))
        })
    }

    fn model_context_window(
        &self,
        _target: Option<ModelTargetOptions>,
    ) -> RuntimeFuture<'_, ModelContextWindow> {
        Box::pin(async move {
            Ok(ModelContextWindow {
                model: model_ref(),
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

struct ScriptedBackend {
    state: Arc<ScriptedState>,
    round: Mutex<Option<Vec<Chunk>>>,
}

impl PreparedCallBackend for ScriptedBackend {
    fn stream(&self, input: AdapterCall) -> ChunkStream {
        if let Some(observe) = &self.state.observe {
            observe(&input);
        }
        self.state.sends.fetch_add(1, Ordering::SeqCst);
        let round = self
            .round
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
            .unwrap_or_default();
        Box::pin(futures_util::stream::iter(round))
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

/// 发布脚本化 ModelPort 服务槽的测试提供方（真实 ModelPortAdapter＋脚本绑定）。
pub struct ScriptedModelPortPlugin;

impl Plugin for ScriptedModelPortPlugin {
    type Config = Arc<AgentKernelModelPortService>;
    type Input = Arc<AgentKernelModelPortService>;
    type PrepareError = std::convert::Infallible;
    type ApplyError = std::io::Error;
    fn name(&self) -> &str {
        AgentKernelModelPortService::NAME
    }
    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }
    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(
        &self,
        ctx: PluginRunContext,
        input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        ctx.provide(input.clone()).map_err(std::io::Error::other)?;
        Ok(())
    }
}

/// 构造脚本化 ModelPort 服务与物理发送计数器。
pub fn scripted_model_port(
    rounds: Vec<Vec<Chunk>>,
) -> (Arc<AgentKernelModelPortService>, Arc<AtomicUsize>) {
    scripted_model_port_observed(rounds, None)
}

pub fn scripted_model_port_observed(
    rounds: Vec<Vec<Chunk>>,
    observe: Option<ModelObserver>,
) -> (Arc<AgentKernelModelPortService>, Arc<AtomicUsize>) {
    let state = Arc::new(ScriptedState {
        rounds: Mutex::new(rounds.into_iter().collect()),
        sends: Arc::new(AtomicUsize::new(0)),
        observe,
    });
    let sends = state.sends.clone();
    let binder = Arc::new(ScriptedBinder(state));
    let adapter = ModelPortAdapter::new(binder, AdapterOptions::default());
    let service = Arc::new(AgentKernelModelPortService {
        api: Box::new(adapter),
    });
    (service, sends)
}

// ---- 工具与权限 ----

pub fn tool_name(value: &str) -> ToolName {
    ToolName::new(value).unwrap()
}

/// 计数工具：permit 后原子提交一次外部效果。
pub fn counting_tool(name: &str, counter: Arc<AtomicUsize>, mode: RuntimeMode) -> ToolDefinition {
    let executor: ToolExecutor = Arc::new(move |_execution| {
        let counter = counter.clone();
        Box::pin(async move {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(tool_execution_contracts::ToolBodyOutput::Produced(
                tool_execution_contracts::ToolRawOutput::new(json!("ok")),
            ))
        })
    });
    let resolver: tool_execution_contracts::ToolExecutionModeResolver = Arc::new(move |_| Ok(mode));
    let descriptor: tool_execution_contracts::ToolOutputDescriptor = Arc::new(|raw| {
        raw.value()
            .as_str()
            .map(tool_execution_contracts::ToolResult::text)
            .ok_or_else(|| tool_execution_contracts::ToolRuntimeError::Execution {
                detail: "fixture expected raw text".into(),
            })
    });
    ToolDefinition::new(
        tool_name(name),
        "Arbitrary registered tool",
        json!({"type":"object"}),
        vec![],
        Some(resolver),
        executor,
        descriptor,
    )
    .unwrap()
}

pub fn view(name: &str, mode: ToolExecutionMode) -> ToolDefinitionView {
    ToolDefinitionView {
        tool_name: name.to_owned(),
        description: "Arbitrary registered tool".to_owned(),
        input_schema: json!({"type":"object"}),
        execution_mode: mode,
        idempotency: Some(IdempotencyCapability {
            key_required: false,
        }),
        receipt_query: Some(ReceiptCapability { queryable: true }),
    }
}

pub fn audit_pure(names: &[&str]) -> ToolHookAudit {
    let mut audit = ToolHookAudit::new();
    for name in names {
        audit = audit.classify(tool_name(name), ToolHookClassification::pure());
    }
    audit
}

/// 工具能力边界键：与 KernelToolPort.prepare_and_gate 相同的绑定摘要。
pub fn capability_key(name: &str) -> String {
    digest::tool_binding_digest(name, "Arbitrary registered tool", &json!({"type":"object"}))
        .unwrap()
        .value
}

pub fn capability(risk: RiskLevel) -> ToolCapability {
    ToolCapability {
        plugin_id: "tool-plugin".to_owned(),
        plugin_version: "1".to_owned(),
        capability: "tool-exec".to_owned(),
        action: "execute".to_owned(),
        permissions: BTreeSet::from(["tool-exec".to_owned()]),
        risk,
    }
}

pub fn gateway() -> Arc<Mutex<CapabilityGateway>> {
    let gateway = Arc::new(Mutex::new(CapabilityGateway::default()));
    gateway
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .register_permissions("tool-plugin", ["tool-exec".to_owned()]);
    gateway
}

/// 可信上下文工厂：绑定工具运行时根作用域。
pub fn context_factory(authority: Arc<ToolAuthority>) -> ToolContextFactory {
    Arc::new(move |request| {
        let caller = authority
            .caller(
                request.run_id.as_str().into(),
                request.turn_id.as_str().into(),
                vec![],
            )
            .map_err(|_| kernel_err("caller"))?;
        let access = tool_execution_contracts::ToolAccessPolicy::new(
            caller,
            authority.root_scope(),
            None,
            BTreeSet::new(),
        )
        .map_err(|_| kernel_err("access"))?;
        let mut context = CallContext::new(
            request.call_id.as_str().into(),
            request.run_id.as_str().into(),
            Instant::now() + Duration::from_secs(30),
            request.turn_id.as_str().into(),
        );
        context.session_id = Some(request.turn_id.as_str().into());
        ToolCallContext::new(context, access).map_err(|_| kernel_err("context"))
    })
}

fn kernel_err(label: &str) -> core_contracts::agent_kernel::KernelError {
    core_contracts::agent_kernel::KernelError::new(
        core_contracts::agent_kernel::KernelErrorCode::InvalidInput,
        format!("fixture context {label}"),
    )
}

// ---- RunBinding 与事实 ----

pub fn binding(catalog_digest: Digest) -> RunBinding {
    RunBinding {
        schema_version: 1,
        subject: SubjectRef {
            subject_kind: "user".to_owned(),
            subject_id: "subject-1".into(),
        },
        subject_digest: test_digest("subject"),
        model: core_contracts::agent_kernel::ModelBinding {
            logical: model_ref(),
            resolved: model_ref(),
        },
        tool_catalog_digest: catalog_digest,
        policy_generation: 1,
        policy_digest: test_digest("policy"),
        permission_boundary_digest: test_digest("boundary"),
        config_snapshot_digest: test_digest("config"),
        limits: RunLimits {
            max_turns: Some(8),
            max_total_tokens: Some(100_000),
            total_time_ms: Some(60_000),
        },
    }
}

pub fn start_request(turn: &str, op: &str, input: &str, catalog_digest: Digest) -> StartRunRequest {
    StartRunRequest {
        confirmed_input: None,
        schema_version: 1,
        operation_id: OperationId::new(op),
        turn_id: TurnId::new(turn),
        input: input.to_owned(),
        binding: binding(catalog_digest),
    }
}

pub async fn facts(store: &SqliteRunStore, turn: &str) -> Vec<FactEnvelope> {
    use agent_runtime_contracts::agent_kernel::RunStore;
    store
        .history(HistoryQuery {
            turn_id: TurnId::new(turn),
            run_id: None,
            after_commit_seq: None,
            limit: 1_000,
        })
        .await
        .unwrap()
        .facts
}

pub fn fact_kinds(facts: &[FactEnvelope]) -> Vec<FactKind> {
    facts.iter().map(|f| f.fact.kind()).collect()
}

/// 过滤关键事实类别序列（忽略过程事实）。
pub fn key_sequence(facts: &[FactEnvelope]) -> Vec<FactKind> {
    facts
        .iter()
        .map(|f| f.fact.kind())
        .filter(|kind| {
            matches!(
                kind,
                FactKind::ModelResponseCommitted
                    | FactKind::ExecutionPermitted
                    | FactKind::ToolOutcomeCommitted
                    | FactKind::RunTerminal
            )
        })
        .collect()
}

/// 内存 journal 发布接缝：供 bare 装配挂载 EventSink 服务槽。
pub fn memory_event_bus() -> Arc<dyn codeagent_plugin_agent_kernel::PublicationBus> {
    let journal = agent_event_journal::EventJournal::temporary().unwrap();
    Arc::new(codeagent_plugin_agent_kernel::JournalPublicationBus::new(
        Arc::new(journal),
    ))
}

// ---- 临时目录 ----

pub struct TempDb {
    dir: PathBuf,
}
impl TempDb {
    pub fn path(&self) -> PathBuf {
        self.dir.join("run-store.sqlite")
    }
    pub fn receipt_path(&self) -> PathBuf {
        self.dir.join("receipt.sqlite")
    }
    pub fn dir(&self) -> PathBuf {
        self.dir.clone()
    }
}
impl Drop for TempDb {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}
pub fn temp_db() -> TempDb {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|e| e.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "pr6-kernel-{}-{sequence}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    TempDb { dir }
}
