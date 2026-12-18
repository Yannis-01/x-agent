//! PR-6 bootstrap 并行装配验证：kernel 代次 active、缺端口 fail-closed、
//! 经真实端口黄金两轮＋审批恢复、逆序退役。一致性驱动器经 kernel 真实端口驱动。

#[path = "support.rs"]
mod support;

use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use agent_runtime_contracts::agent_kernel::{
    AgentKernelLoopFactoryService, AgentKernelModelPortService, AgentKernelPolicyService,
    AgentKernelRunStoreService, AgentKernelRuntimeService, AgentKernelToolPortService,
    ResumeRunRequest, RunState, RunTerminal,
};
use codeagent_plugin_agent_kernel::{AgentKernelEventSinkService, PLUGIN_ID, SqliteRunStore};
use codeagent_plugin_authorization_and_approval::{
    gateway::RiskLevel,
    kernel_policy::{
        ApprovalState, KernelPolicyAdapter, KernelPolicyAssembly, MemoryApprovalLedger,
    },
};
use codeagent_plugin_tool_runtime::{
    KernelToolPortConfig, ToolRuntimeLimits, ToolRuntimeProviderPlugin,
};
use cordis_rs::{FiberState, Service};
use core_contracts::{
    PluginId,
    agent_kernel::{FactKind, OperationId, RunId},
};
use model_access_contracts::inference::Chunk;
use support::*;
use tool_execution_contracts::{ToolAuthority, ToolCatalog, ToolRuntimeService};

use core_bootstrap_agent_kernel as agent_kernel;
use core_bootstrap_agent_kernel::{
    AgentKernelAssembly,
    host_adapter::{RunCallContext, RunCallContexts},
};

fn host(
    runtime: &mut codeagent_plugin_plugin_framework::BuiltinRuntime,
) -> crate::service::KernelRuntimeHost<'_> {
    crate::service::KernelRuntimeHost(runtime)
}
use crate::service::builtin_runtime::BuiltinRuntime;
use crate::{AgentKernelStartup, LocalService};
use agent_runtime_contracts::services::AgentRuntimeService;
use codeagent_plugin_cac_llm::{CatalogConfig, ProviderRegistration};
use codeagent_plugin_configuration_and_feature_flags::Profile;
use codeagent_plugin_model_providers::LoopbackModelProvider;
use core_contracts::ModelRef;
use std::{net::SocketAddr, path::Path};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::oneshot,
    time::timeout,
};

type RuntimeMode = tool_execution_contracts::ToolExecutionMode;

/// 测试用延迟策略：不隐藏任何可延迟工具，清单返回运行时当前可见的全部工具。
struct NoDeferral;
impl tool_execution_contracts::ToolDeferralPolicy for NoDeferral {
    fn should_defer(&self, _context: tool_execution_contracts::DeferralContext<'_>) -> bool {
        false
    }
}

/// 挂载真实工具运行时，返回服务与授权句柄。
async fn mount_tool_runtime(
    runtime: &mut BuiltinRuntime,
) -> (Arc<ToolRuntimeService>, Arc<ToolAuthority>) {
    use codeagent_plugin_observability_service::{OperationRecordLimits, OperationRecordsHost};
    let authority = Arc::new(ToolAuthority::new());
    let n = |v| std::num::NonZeroUsize::new(v).unwrap();
    let limits = OperationRecordLimits {
        max_operations: n(256),
        max_active: n(128),
        max_marks: n(32),
        max_query: n(256),
        max_storage_bytes: n(4 * 1024 * 1024),
    };
    let recorder = OperationRecordsHost::new(limits).unwrap().recorder();
    let host = Arc::new(
        codeagent_plugin_tool_runtime::ToolRuntimeHost::new(
            Arc::clone(&authority),
            ToolRuntimeLimits::default(),
            tokio::runtime::Handle::current(),
            recorder,
        )
        .unwrap(),
    );
    runtime
        .mount(
            PluginId::from(ToolRuntimeService::NAME),
            ToolRuntimeProviderPlugin,
            host,
        )
        .await
        .unwrap();
    let service = runtime.service::<ToolRuntimeService>().unwrap();
    (service, authority)
}

/// 预发布脚本化 ModelPort 服务槽（真实 ModelPortAdapter＋脚本绑定）。
async fn provide_model_port(
    runtime: &mut BuiltinRuntime,
    rounds: Vec<Vec<Chunk>>,
) -> Arc<AtomicUsize> {
    let (service, sends) = scripted_model_port(rounds);
    runtime
        .mount(
            PluginId::from(AgentKernelModelPortService::NAME),
            ScriptedModelPortPlugin,
            service,
        )
        .await
        .unwrap();
    sends
}

/// 构造一致性装配输入：固定目录、能力边界、内存审批真值、内存 EventSink 接缝。
fn assembly(
    db: &TempDb,
    authority: Arc<ToolAuthority>,
    tools: &[(&str, RuntimeMode)],
    risk: RiskLevel,
) -> (AgentKernelAssembly, Arc<MemoryApprovalLedger>) {
    let views: Vec<_> = tools
        .iter()
        .map(|(name, mode)| {
            let kernel_mode = match mode {
                RuntimeMode::Parallel => {
                    agent_runtime_contracts::agent_kernel::ToolExecutionMode::Concurrent
                }
                _ => agent_runtime_contracts::agent_kernel::ToolExecutionMode::Exclusive,
            };
            view(name, kernel_mode)
        })
        .collect();
    let names: Vec<&str> = tools.iter().map(|(name, _)| *name).collect();
    let mut capabilities = BTreeMap::new();
    for name in &names {
        capabilities.insert(capability_key(name), capability(risk));
    }
    let ledger = Arc::new(MemoryApprovalLedger::new());
    let assembly = AgentKernelAssembly::new(
        KernelToolPortConfig {
            ownership: Default::default(),
            hook_audit: audit_pure(&names),
            catalog: views,
            receipt_path: db.receipt_path(),
            context: context_factory(authority),
        },
        capabilities,
        std::collections::BTreeSet::new(),
        ledger.clone(),
        Some(memory_event_bus()),
    );
    (assembly, ledger)
}

/// 注册计数工具到真实工具运行时。
fn register_tools(
    service: &ToolRuntimeService,
    authority: &ToolAuthority,
    tools: &[(&str, RuntimeMode)],
) -> Vec<Arc<AtomicUsize>> {
    tools
        .iter()
        .map(|(name, mode)| {
            let counter = Arc::new(AtomicUsize::new(0));
            let definition = counting_tool(name, counter.clone(), *mode);
            service
                .register(
                    &authority.root_scope(),
                    definition,
                    tool_execution_contracts::ToolRegistrationOptions::new(
                        tool_execution_contracts::ToolRegistrationOwner::new(),
                        tool_execution_contracts::ToolSourceId::new("fixture/source").unwrap(),
                    ),
                )
                .unwrap();
            counter
        })
        .collect()
}

async fn start_via_factory(
    runtime: &BuiltinRuntime,
    turn: &str,
    op: &str,
    catalog_digest: core_contracts::agent_kernel::Digest,
) -> agent_runtime_contracts::agent_kernel::RunHandle {
    let factory = runtime
        .context()
        .get::<AgentKernelLoopFactoryService>()
        .unwrap();
    let request = start_request(turn, op, "hi", catalog_digest);
    factory
        .call_async(|lease, _| async move { lease.api.start(request).await })
        .await
        .unwrap()
        .unwrap()
}

async fn resume_via_factory(
    runtime: &BuiltinRuntime,
    run_id: RunId,
    expected_revision: u64,
    op: &str,
) {
    let factory = runtime
        .context()
        .get::<AgentKernelLoopFactoryService>()
        .unwrap();
    let request = ResumeRunRequest {
        schema_version: 1,
        operation_id: OperationId::new(op),
        run_id,
        expected_revision,
    };
    factory
        .call_async(|lease, _| async move { lease.api.resume(request).await })
        .await
        .unwrap()
        .unwrap();
}

async fn snapshot(
    runtime: &BuiltinRuntime,
    run_id: RunId,
) -> agent_runtime_contracts::agent_kernel::RunSnapshot {
    let service = runtime
        .context()
        .get::<AgentKernelRuntimeService>()
        .unwrap();
    service
        .call_async(|lease, _| async move { lease.api.snapshot(run_id).await })
        .await
        .unwrap()
        .unwrap()
}

async fn wait_terminal(runtime: &BuiltinRuntime, run_id: &RunId) -> RunState {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let state = snapshot(runtime, run_id.clone()).await.state;
        if matches!(state, RunState::Terminated(_)) {
            return state;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "run did not terminate in time"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn wait_state(runtime: &BuiltinRuntime, run_id: &RunId, target: RunState) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let state = snapshot(runtime, run_id.clone()).await.state;
        if state == target {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "run did not reach {target:?}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// 打开与装配相同路径的 RunStore 句柄，供审批答复镜像写入。
fn approval_writer(data_dir: &std::path::Path) -> Arc<SqliteRunStore> {
    Arc::new(SqliteRunStore::open(data_dir.join("db").join("agent-kernel.sqlite")).unwrap())
}

/// 固定目录摘要（与装配冻结目录一致）。
fn catalog_digest(tools: &[(&str, RuntimeMode)]) -> core_contracts::agent_kernel::Digest {
    let views: Vec<_> = tools
        .iter()
        .map(|(name, mode)| {
            let kernel_mode = match mode {
                RuntimeMode::Parallel => {
                    agent_runtime_contracts::agent_kernel::ToolExecutionMode::Concurrent
                }
                _ => agent_runtime_contracts::agent_kernel::ToolExecutionMode::Exclusive,
            };
            view(name, kernel_mode)
        })
        .collect();
    codeagent_plugin_tool_runtime::FrozenCatalog::new(views)
        .unwrap()
        .digest
}

/// 生产装配：以 Tool Runtime 当前注册的全部工具作为内核固定清单，
/// 每个工具都登记为“权限由工具运行时原有流程负责”。
#[tokio::test]
async fn real_assembly_freezes_every_registered_tool_on_the_legacy_permission_path() {
    let runtime_dir = tempfile::tempdir().unwrap();
    let mut runtime = BuiltinRuntime::new();
    let (service, authority) = mount_tool_runtime(&mut runtime).await;
    register_tools(
        &service,
        &authority,
        &[
            ("count.a", RuntimeMode::Exclusive),
            ("count.b", RuntimeMode::Parallel),
        ],
    );
    runtime
        .mount_service::<_, context_management_contracts::ToolCatalogService>(
            codeagent_plugin_tool_runtime::ToolCatalogProviderPlugin,
            codeagent_plugin_tool_runtime::ToolCatalogProviderInput {
                runtime: service.clone(),
                authority: authority.clone(),
                policy: Arc::new(NoDeferral),
                policies: Arc::new(codeagent_plugin_tool_runtime::AgentPolicyRegistry::new()),
            },
        )
        .await
        .unwrap();
    let catalog = runtime
        .service::<context_management_contracts::ToolCatalogService>()
        .unwrap();
    let assembly = agent_kernel::real_assembly(
        runtime_dir.path(),
        &catalog,
        authority,
        Arc::new(RunCallContexts::new()),
    )
    .unwrap();

    let mut names: Vec<String> = assembly
        .tool_catalog()
        .iter()
        .map(|view| view.tool_name.clone())
        .collect();
    names.sort();
    assert_eq!(names, vec!["count.a".to_owned(), "count.b".to_owned()]);
    for view in assembly.tool_catalog() {
        let name = tool_execution_contracts::ToolName::new(view.tool_name.clone()).unwrap();
        let audit = assembly
            .tool_hook_audit(&name)
            .expect("every catalog tool is audited");
        assert!(
            audit.legacy_permission_path,
            "{} must keep the runtime permission path",
            view.tool_name
        );
        assert!(audit.is_auto_executable());
    }
}

/// 工具调用上下文按 run_id 取回：会话、Agent 与实例级 allow/deny 与 v2 一致；
/// 未登记的 Run 不构造任何工具调用。
#[tokio::test]
async fn call_context_is_bound_to_the_run_and_honours_the_agent_tool_policy() {
    let runtime_dir = tempfile::tempdir().unwrap();
    let mut runtime = BuiltinRuntime::new();
    let (service, authority) = mount_tool_runtime(&mut runtime).await;
    register_tools(&service, &authority, &[("count.a", RuntimeMode::Exclusive)]);
    runtime
        .mount_service::<_, context_management_contracts::ToolCatalogService>(
            codeagent_plugin_tool_runtime::ToolCatalogProviderPlugin,
            codeagent_plugin_tool_runtime::ToolCatalogProviderInput {
                runtime: service.clone(),
                authority: authority.clone(),
                policy: Arc::new(NoDeferral),
                policies: Arc::new(codeagent_plugin_tool_runtime::AgentPolicyRegistry::new()),
            },
        )
        .await
        .unwrap();
    let catalog = runtime
        .service::<context_management_contracts::ToolCatalogService>()
        .unwrap();
    let contexts = Arc::new(RunCallContexts::new());
    let assembly = agent_kernel::real_assembly(
        runtime_dir.path(),
        &catalog,
        authority,
        Arc::clone(&contexts),
    )
    .unwrap();

    let session = core_contracts::SessionId::from("session-1");
    contexts
        .register(
            &RunId::new("run-1"),
            RunCallContext {
                session_id: session.clone(),
                agent_id: "agent-1".to_owned(),
                tool_policy: Some(
                    agent_runtime_contracts::execution_and_scheduling::ToolPolicy {
                        allow: None,
                        deny: vec!["count.b".to_owned()],
                        allow_background: Some(false),
                    },
                ),
            },
        )
        .unwrap();

    let request = |run: &str| agent_runtime_contracts::agent_kernel::PrepareToolCall {
        turn_id: core_contracts::TurnId::new("turn-1"),
        run_id: RunId::new(run),
        call_id: core_contracts::agent_kernel::CallId::new("call-1"),
        tool_name: "count.a".to_owned(),
        arguments: serde_json::json!({}),
        tool_catalog_digest: core_contracts::agent_kernel::Digest::new(
            core_contracts::agent_kernel::DigestAlgorithm::Sha256,
            "0".repeat(64),
        )
        .unwrap(),
    };

    // 已登记的 Run：会话、后台开关与工具策略都来自登记的调用背景。
    let context = (assembly.tool().context)(&request("run-1")).unwrap();
    assert_eq!(context.request().session_id.as_ref(), Some(&session));
    assert!(!context.request().allow_background);
    let access = context.access();
    let allowed = tool_execution_contracts::ToolName::new("count.a").unwrap();
    let denied = tool_execution_contracts::ToolName::new("count.b").unwrap();
    assert!(access.permits_name(&allowed));
    assert!(
        !access.permits_name(&denied),
        "the agent deny list still applies"
    );
    assert_eq!(access.caller().agent_id().as_str(), "agent-1");

    // 未登记的 Run：fail-closed，不构造任何工具调用。
    let error = (assembly.tool().context)(&request("run-unknown")).unwrap_err();
    assert_eq!(
        error.code,
        core_contracts::agent_kernel::KernelErrorCode::NotReady
    );
}

#[tokio::test]
async fn assembly_activates_kernel_and_retires_in_reverse() {
    let db = temp_db();
    std::fs::create_dir_all(db.dir().join("db")).unwrap();
    let mut runtime = BuiltinRuntime::new();
    let (tool_service, authority) = mount_tool_runtime(&mut runtime).await;
    let _counters = register_tools(
        &tool_service,
        &authority,
        &[("tool-a", RuntimeMode::Exclusive)],
    );
    let _sends = provide_model_port(&mut runtime, vec![text_round("hello")]).await;
    let (assembly, _ledger) = assembly(
        &db,
        authority,
        &[("tool-a", RuntimeMode::Exclusive)],
        RiskLevel::Low,
    );

    let activation = agent_kernel::mount(&mut host(&mut runtime), gateway(), &db.dir(), assembly)
        .await
        .unwrap();
    assert!(!activation.is_empty());
    assert_eq!(
        runtime
            .settled_state(&PluginId::from(PLUGIN_ID))
            .await
            .unwrap(),
        Some(FiberState::Active)
    );
    assert_eq!(
        runtime
            .settled_state(&PluginId::from(PLUGIN_ID))
            .await
            .unwrap(),
        Some(FiberState::Active)
    );
    assert!(runtime.service::<AgentKernelRunStoreService>().is_ok());
    assert!(runtime.service::<AgentKernelPolicyService>().is_ok());
    assert!(runtime.service::<AgentKernelToolPortService>().is_ok());
    assert!(runtime.service::<AgentKernelModelPortService>().is_ok());
    assert!(runtime.service::<AgentKernelEventSinkService>().is_ok());
    assert!(runtime.service::<AgentKernelLoopFactoryService>().is_ok());
    assert!(runtime.service::<AgentKernelRuntimeService>().is_ok());

    agent_kernel::retire(&mut host(&mut runtime), activation)
        .await
        .unwrap();
    assert!(runtime.service::<AgentKernelLoopFactoryService>().is_err());
    assert!(runtime.service::<AgentKernelRuntimeService>().is_err());
    assert!(runtime.service::<AgentKernelRunStoreService>().is_err());
    assert!(runtime.service::<AgentKernelPolicyService>().is_err());
    assert!(runtime.service::<AgentKernelToolPortService>().is_err());
}

#[tokio::test]
async fn missing_required_port_fail_closed() {
    let db = temp_db();
    std::fs::create_dir_all(db.dir().join("db")).unwrap();
    let mut runtime = BuiltinRuntime::new();
    // 故意不挂载 ToolRuntimeService：ToolPort 提供方缺必需依赖，内核 fail-closed。
    let authority = Arc::new(ToolAuthority::new());
    let _sends = provide_model_port(&mut runtime, vec![text_round("hello")]).await;
    let (assembly, _ledger) = assembly(
        &db,
        authority,
        &[("tool-a", RuntimeMode::Exclusive)],
        RiskLevel::Low,
    );

    let activation = agent_kernel::mount(&mut host(&mut runtime), gateway(), &db.dir(), assembly)
        .await
        .unwrap();
    // 给依赖解析一点时间；四端口未齐，内核不得激活，执行服务不得发布。
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_ne!(
        runtime
            .settled_state(&PluginId::from(PLUGIN_ID))
            .await
            .unwrap(),
        Some(FiberState::Active)
    );
    assert!(runtime.service::<AgentKernelLoopFactoryService>().is_err());
    assert!(runtime.service::<AgentKernelRuntimeService>().is_err());
    agent_kernel::retire(&mut host(&mut runtime), activation)
        .await
        .unwrap();
}

#[tokio::test]
async fn golden_two_rounds_through_real_ports() {
    let db = temp_db();
    std::fs::create_dir_all(db.dir().join("db")).unwrap();
    let mut runtime = BuiltinRuntime::new();
    let (tool_service, authority) = mount_tool_runtime(&mut runtime).await;
    let tools = [
        ("tool-a", RuntimeMode::Parallel),
        ("tool-b", RuntimeMode::Parallel),
    ];
    let counters = register_tools(&tool_service, &authority, &tools);
    let rounds = vec![
        tool_round(
            "working",
            &[
                ("call-a", "tool-a", serde_json::json!({"x":1})),
                ("call-b", "tool-b", serde_json::json!({"x":2})),
            ],
        ),
        text_round("done"),
    ];
    let sends = provide_model_port(&mut runtime, rounds).await;
    let (assembly, _ledger) = assembly(&db, authority.clone(), &tools, RiskLevel::Low);
    let digest = catalog_digest(&tools);

    let activation = agent_kernel::mount(&mut host(&mut runtime), gateway(), &db.dir(), assembly)
        .await
        .unwrap();
    assert_eq!(
        runtime
            .settled_state(&PluginId::from(PLUGIN_ID))
            .await
            .unwrap(),
        Some(FiberState::Active)
    );

    let handle = start_via_factory(&runtime, "turn-golden", "op-golden", digest.clone()).await;
    let state = wait_terminal(&runtime, &handle.run_id).await;
    assert_eq!(state, RunState::Terminated(RunTerminal::Completed));

    let store = approval_writer(&db.dir());
    let all = facts(&store, "turn-golden").await;
    assert_eq!(
        key_sequence(&all),
        vec![
            FactKind::ModelResponseCommitted,
            FactKind::ExecutionPermitted,
            FactKind::ExecutionPermitted,
            FactKind::ToolOutcomeCommitted,
            FactKind::ToolOutcomeCommitted,
            FactKind::ModelResponseCommitted,
            FactKind::RunTerminal,
        ]
    );
    assert_eq!(sends.load(Ordering::SeqCst), 2);
    assert_eq!(counters[0].load(Ordering::SeqCst), 1);
    assert_eq!(counters[1].load(Ordering::SeqCst), 1);
    assert_eq!(
        all.iter()
            .filter(|f| f.fact.kind() == FactKind::RunTerminal)
            .count(),
        1
    );

    agent_kernel::retire(&mut host(&mut runtime), activation)
        .await
        .unwrap();
}

#[tokio::test]
async fn approval_recovery_single_effect_and_completed() {
    let db = temp_db();
    std::fs::create_dir_all(db.dir().join("db")).unwrap();
    let mut runtime = BuiltinRuntime::new();
    let (tool_service, authority) = mount_tool_runtime(&mut runtime).await;
    let tools = [("tool-a", RuntimeMode::Exclusive)];
    let counters = register_tools(&tool_service, &authority, &tools);
    let rounds = vec![
        tool_round(
            "need approval",
            &[("call-a", "tool-a", serde_json::json!({"x":1}))],
        ),
        text_round("approved and done"),
    ];
    let sends = provide_model_port(&mut runtime, rounds).await;
    let (assembly, ledger) = assembly(&db, authority.clone(), &tools, RiskLevel::High);
    let digest = catalog_digest(&tools);
    let gateway = gateway();

    let activation = agent_kernel::mount(
        &mut host(&mut runtime),
        gateway.clone(),
        &db.dir(),
        assembly,
    )
    .await
    .unwrap();
    assert_eq!(
        runtime
            .settled_state(&PluginId::from(PLUGIN_ID))
            .await
            .unwrap(),
        Some(FiberState::Active)
    );

    let handle = start_via_factory(&runtime, "turn-approval", "op-approval", digest.clone()).await;
    wait_state(&runtime, &handle.run_id, RunState::WaitingExternal).await;

    let store = approval_writer(&db.dir());
    let parked = facts(&store, "turn-approval").await;
    assert!(
        parked
            .iter()
            .any(|f| f.fact.kind() == FactKind::ApprovalPending)
    );
    assert!(
        parked
            .iter()
            .any(|f| f.fact.kind() == FactKind::WaitingExternal)
    );
    assert!(
        !parked
            .iter()
            .any(|f| f.fact.kind() == FactKind::ExecutionPermitted)
    );
    assert_eq!(counters[0].load(Ordering::SeqCst), 0);
    let revision_before = snapshot(&runtime, handle.run_id.clone()).await.revision;

    // 经真实 Policy 适配器答复审批（共享审批真值＋镜像写入同一 RunStore）。
    let approval_id = parked
        .iter()
        .find_map(|f| match &f.fact {
            core_contracts::agent_kernel::DurableFact::ApprovalPending { approval } => {
                Some(approval.approval_id.clone())
            }
            _ => None,
        })
        .unwrap();
    let writer = approval_writer(&db.dir());
    let mut tools_map = BTreeMap::new();
    tools_map.insert(capability_key("tool-a"), capability(RiskLevel::High));
    let answer = KernelPolicyAdapter::new(KernelPolicyAssembly {
        approval_deadline: codeagent_plugin_authorization_and_approval::kernel_policy::ApprovalDeadlinePolicy::UntilCancelled,
        gateway: gateway.clone(),
        ledger: ledger.clone(),
        writer,
        tools: tools_map,

        legacy_permission_tools: std::collections::BTreeSet::new(),
        tool_verdict: None,
    });
    answer
        .record_decision(&approval_id, ApprovalState::Approved, "idem-approve")
        .await
        .unwrap();

    // 审批镜像写入推进了 Turn 修订；接管须以当前修订换发新 fence。
    let revision_after = snapshot(&runtime, handle.run_id.clone()).await.revision;
    assert!(revision_after > revision_before);
    resume_via_factory(&runtime, handle.run_id.clone(), revision_after, "op-resume").await;
    let state = wait_terminal(&runtime, &handle.run_id).await;
    assert_eq!(state, RunState::Terminated(RunTerminal::Completed));

    let all = facts(&store, "turn-approval").await;
    assert_eq!(sends.load(Ordering::SeqCst), 2);
    assert_eq!(counters[0].load(Ordering::SeqCst), 1);
    assert_eq!(
        all.iter()
            .filter(|f| f.fact.kind() == FactKind::ExecutionPermitted)
            .count(),
        1
    );
    assert_eq!(
        all.iter()
            .filter(|f| f.fact.kind() == FactKind::ApprovalPending)
            .count(),
        1
    );
    assert_eq!(
        all.iter()
            .filter(|f| f.fact.kind() == FactKind::RunTerminal)
            .count(),
        1
    );

    agent_kernel::retire(&mut host(&mut runtime), activation)
        .await
        .unwrap();
}

// ---- 服务端到端：kernel 代次并行 active，v2 仍权威，公开协议零变化 ----

const AUTH: &str = "pr6-server-test";

async fn start_server(
    directory: &Path,
    enabled: bool,
) -> (
    SocketAddr,
    cordis_rs::Context,
    oneshot::Sender<()>,
    tokio::task::JoinHandle<std::io::Result<()>>,
) {
    let service = LocalService::open_with_agent_kernel(
        directory,
        "127.0.0.1:0".parse().unwrap(),
        AUTH,
        &Profile::default(),
        AgentKernelStartup {
            enabled,
            facade: false,
        },
    )
    .await
    .unwrap();
    let address = service.local_addr().unwrap();
    let context = service.cordis_context();
    let gateway = service.artifact_gateway();
    let route =
        LoopbackModelProvider::new("127.0.0.1:9".parse().unwrap(), "model-a", Some("key-a"))
            .unwrap()
            .with_dispatch_fingerprint(None);
    let config = CatalogConfig {
        default: ModelRef {
            provider_id: Some("first".into()),
            model_id: "model-a".into(),
        },
        providers: [ProviderRegistration {
            id: "first".into(),
            name: "first".into(),
            models: [("model-a".into(), route)].into(),
        }]
        .into(),
    };
    let (stop, stopped) = oneshot::channel();
    let server = tokio::spawn(service.serve_with_model_catalog(config, gateway, async {
        let _ = stopped.await;
    }));
    (address, context, stop, server)
}

async fn http_get(address: SocketAddr, path: &str) -> (u16, serde_json::Value) {
    timeout(Duration::from_secs(10), async {
        let mut socket = TcpStream::connect(address).await.unwrap();
        let message = format!(
            "GET {path} HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {AUTH}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
        );
        socket.write_all(message.as_bytes()).await.unwrap();
        let mut response = String::new();
        socket.read_to_string(&mut response).await.unwrap();
        let (headers, body) = response.split_once("\r\n\r\n").unwrap();
        let status = headers.split_whitespace().nth(1).unwrap().parse().unwrap();
        let body = serde_json::from_str(body).unwrap_or_else(|_| serde_json::Value::String(body.to_owned()));
        (status, body)
    })
    .await
    .unwrap()
}

async fn wait_kernel(context: &cordis_rs::Context, present: bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let found = context.get::<AgentKernelLoopFactoryService>().is_ok();
        if found == present {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "kernel presence={present} not reached"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn server_startup_kernel_active_v2_authoritative_public_protocol_unchanged() {
    let enabled_dir = tempfile::tempdir().unwrap();
    let (address, context, stop, server) = start_server(enabled_dir.path(), true).await;
    wait_kernel(&context, true).await;
    // kernel 代次 active，但 v2 仍是唯一权威执行服务。
    assert!(context.get::<AgentKernelLoopFactoryService>().is_ok());
    assert!(context.get::<AgentKernelRuntimeService>().is_ok());
    assert!(context.get::<AgentRuntimeService>().is_ok());
    // 公开协议零变化：既有 v2 路由照常应答。
    let (status, body) = http_get(address, "/api/v2/question").await;
    assert_eq!(status, 200);
    assert_eq!(body, serde_json::json!([]));
    stop.send(()).unwrap();
    timeout(Duration::from_secs(15), server)
        .await
        .unwrap()
        .unwrap()
        .unwrap();

    // 默认关闭：不装配 kernel，v2 与公开协议不变。
    let disabled_dir = tempfile::tempdir().unwrap();
    let (address2, context2, stop2, server2) = start_server(disabled_dir.path(), false).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(context2.get::<AgentKernelLoopFactoryService>().is_err());
    assert!(context2.get::<AgentRuntimeService>().is_ok());
    let (status2, body2) = http_get(address2, "/api/v2/question").await;
    assert_eq!(status2, 200);
    assert_eq!(body2, serde_json::json!([]));
    stop2.send(()).unwrap();
    timeout(Duration::from_secs(15), server2)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn real_assembly_executes_a_legacy_tool_through_the_original_runtime() {
    let data_dir = tempfile::tempdir().unwrap();
    let mut runtime = BuiltinRuntime::new();
    let (service, authority) = mount_tool_runtime(&mut runtime).await;
    let counters = register_tools(&service, &authority, &[("count.a", RuntimeMode::Exclusive)]);
    runtime
        .mount_service::<_, context_management_contracts::ToolCatalogService>(
            codeagent_plugin_tool_runtime::ToolCatalogProviderPlugin,
            codeagent_plugin_tool_runtime::ToolCatalogProviderInput {
                runtime: service.clone(),
                authority: authority.clone(),
                policy: Arc::new(NoDeferral),
                policies: Arc::new(codeagent_plugin_tool_runtime::AgentPolicyRegistry::new()),
            },
        )
        .await
        .unwrap();
    let catalog = runtime
        .service::<context_management_contracts::ToolCatalogService>()
        .unwrap();
    let call_contexts = Arc::new(RunCallContexts::new());
    let mut assembly =
        agent_kernel::real_assembly(data_dir.path(), &catalog, authority, call_contexts.clone())
            .unwrap();
    assembly.set_event_bus(Some(memory_event_bus()));
    assert!(
        assembly.legacy_permission_tools().contains(
            &codeagent_plugin_tool_runtime::kernel_tool_port::digest::tool_binding_digest(
                "count.a",
                "Arbitrary registered tool",
                &serde_json::json!({"type":"object"}),
            )
            .unwrap()
            .value,
        )
    );
    provide_model_port(
        &mut runtime,
        vec![
            tool_round(
                "call the tool",
                &[("call-a", "count.a", serde_json::json!({}))],
            ),
            text_round("tool completed"),
        ],
    )
    .await;
    let activation = agent_kernel::mount(
        &mut host(&mut runtime),
        Arc::new(std::sync::Mutex::new(
            codeagent_plugin_authorization_and_approval::gateway::CapabilityGateway::default(),
        )),
        data_dir.path(),
        assembly,
    )
    .await
    .unwrap();
    let run_id =
        codeagent_plugin_agent_kernel::r#loop::run_id_for(&OperationId::new("op-real-legacy"));
    call_contexts
        .register(
            &run_id,
            RunCallContext {
                session_id: core_contracts::SessionId::from("session-real-legacy"),
                agent_id: "agent-real-legacy".into(),
                tool_policy: None,
            },
        )
        .unwrap();
    let handle = start_via_factory(
        &runtime,
        "turn-real-legacy",
        "op-real-legacy",
        catalog_digest(&[("count.a", RuntimeMode::Exclusive)]),
    )
    .await;
    assert_eq!(handle.run_id, run_id);
    assert!(matches!(
        wait_terminal(&runtime, &run_id).await,
        RunState::Terminated(RunTerminal::Completed)
    ));
    assert_eq!(
        counters[0].load(Ordering::SeqCst),
        1,
        "the original Tool Runtime executes exactly once"
    );
    let facts = activation_store_facts(data_dir.path(), "turn-real-legacy").await;
    assert!(
        !facts.iter().any(|fact| matches!(
            fact.fact,
            core_contracts::agent_kernel::DurableFact::ApprovalPending { .. }
        )),
        "scheduling grant must not impersonate user approval"
    );
    drop(activation);
}

async fn activation_store_facts(
    data_dir: &Path,
    turn: &str,
) -> Vec<core_contracts::agent_kernel::FactEnvelope> {
    let store = SqliteRunStore::open(data_dir.join("db").join("agent-kernel.sqlite")).unwrap();
    agent_runtime_contracts::agent_kernel::RunStore::history(
        &store,
        agent_runtime_contracts::agent_kernel::HistoryQuery {
            turn_id: core_contracts::TurnId::new(turn),
            run_id: None,
            after_commit_seq: None,
            limit: 1000,
        },
    )
    .await
    .unwrap()
    .facts
}
