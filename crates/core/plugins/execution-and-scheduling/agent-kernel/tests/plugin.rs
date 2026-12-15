//! 插件装配验证：四必需端口注入、服务发布、未就绪不激活、退役失效。

#[path = "support/mod.rs"]
mod support;

use std::sync::Arc;
use std::time::Duration;

use agent_runtime_contracts::agent_kernel::{
    AgentKernelLoopFactoryService, AgentKernelModelPortService, AgentKernelPolicyService,
    AgentKernelRunStoreService, AgentKernelRuntimeService, AgentKernelToolPortService, RunState,
    RunTerminal, StartRunRequest,
};
use codeagent_plugin_agent_kernel::{
    AgentKernelEventSinkService, AgentKernelPlugin, MemoryRunStore, PLUGIN_ID, SharedRunStore,
};
use cordis_plugin_sdk::{Context, InjectSpec, Plugin, PluginRunContext, ResourceError, Runtime};
use core_contracts::TurnId;
use core_contracts::agent_kernel::OperationId;
use support::mocks::{MockModelPort, MockPolicyService, MockToolPort, PolicyScript};
use support::{binding, facts};

fn start_request(turn: &str, op: &str) -> StartRunRequest {
    StartRunRequest {
        confirmed_input: None,
        schema_version: 1,
        operation_id: OperationId::new(op),
        turn_id: TurnId::new(turn),
        input: "hi".to_string(),
        binding: binding(),
    }
}

/// 测试宿主端口提供方：把 mock 四端口发布为契约服务。
struct PortProvider;

struct Ports {
    model: Arc<AgentKernelModelPortService>,
    tools: Arc<AgentKernelToolPortService>,
    store: Arc<AgentKernelRunStoreService>,
    policy: Option<Arc<AgentKernelPolicyService>>,
    events: Arc<AgentKernelEventSinkService>,
}

impl Plugin for PortProvider {
    type Config = Ports;
    type Input = Ports;
    type PrepareError = std::convert::Infallible;
    type ApplyError = ResourceError;
    fn name(&self) -> &str {
        "test.kernel-ports"
    }
    fn prepare(&self, config: Ports) -> Result<Ports, std::convert::Infallible> {
        Ok(config)
    }
    fn inject(&self, _: &Ports) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(&self, ctx: PluginRunContext, input: &Ports) -> Result<(), ResourceError> {
        ctx.provide(input.model.clone())?;
        ctx.provide(input.tools.clone())?;
        ctx.provide(input.store.clone())?;
        ctx.provide(input.events.clone())?;
        if let Some(policy) = &input.policy {
            ctx.provide(policy.clone())?;
        }
        Ok(())
    }
}

async fn provide_ports(context: &Context, store: Arc<MemoryRunStore>, with_policy: bool) {
    let policy = if with_policy {
        Some(Arc::new(AgentKernelPolicyService {
            api: Box::new(MockPolicyService::new(store.clone(), PolicyScript::Allow)),
        }))
    } else {
        None
    };
    let ports = Ports {
        model: Arc::new(AgentKernelModelPortService {
            api: Box::new(MockModelPort::text("hello")),
        }),
        tools: Arc::new(AgentKernelToolPortService {
            api: Box::new(MockToolPort::new(Vec::new(), binding().tool_catalog_digest)),
        }),
        store: Arc::new(AgentKernelRunStoreService {
            api: Box::new(SharedRunStore(store.clone())),
        }),
        policy,
        events: Arc::new(AgentKernelEventSinkService {
            api: Box::new(codeagent_plugin_agent_kernel::MemoryEventSink::new()),
        }),
    };
    context.plugin(PortProvider, ports).await.unwrap();
}

#[tokio::test]
async fn assembly_publishes_factory_and_runtime_and_completes_a_run() {
    let host = Runtime::new(tokio::runtime::Handle::current());
    let context = host.context();
    let store = Arc::new(MemoryRunStore::new());
    provide_ports(&context, store.clone(), true).await;

    assert!(context.get::<AgentKernelLoopFactoryService>().is_err());
    let activation = AgentKernelPlugin::new().activate(&context).await.unwrap();
    assert_eq!(activation.plugin_id(), PLUGIN_ID);
    assert!(context.get::<AgentKernelLoopFactoryService>().is_ok());
    assert!(context.get::<AgentKernelRuntimeService>().is_ok());

    let factory = context.get::<AgentKernelLoopFactoryService>().unwrap();
    let handle = factory
        .call_async(|lease, _| async move {
            lease
                .api
                .start(start_request("turn-plugin", "op-plugin"))
                .await
        })
        .await
        .unwrap()
        .unwrap();

    let runtime = context.get::<AgentKernelRuntimeService>().unwrap();
    let run_id = handle.run_id.clone();
    let state = loop {
        let id = run_id.clone();
        let snapshot = runtime
            .call_async(|lease, _| async move { lease.api.snapshot(id).await })
            .await
            .unwrap()
            .unwrap();
        if let RunState::Terminated(terminal) = snapshot.state {
            break terminal;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    };
    assert_eq!(state, RunTerminal::Completed);
    let all = facts(&*store, "turn-plugin").await;
    assert!(
        all.iter()
            .any(|f| f.fact.kind() == core_contracts::agent_kernel::FactKind::RunTerminal)
    );

    let report = activation.deactivate().await.unwrap();
    assert!(report.cleanup_failures.is_empty());
    assert!(context.get::<AgentKernelLoopFactoryService>().is_err());
    assert!(context.get::<AgentKernelRuntimeService>().is_err());
}

#[tokio::test]
async fn missing_required_port_does_not_activate() {
    let host = Runtime::new(tokio::runtime::Handle::current());
    let context = host.context();
    let store = Arc::new(MemoryRunStore::new());
    provide_ports(&context, store.clone(), false).await; // 缺 PolicyService。

    let activate_context = context.clone();
    let task =
        tokio::spawn(async move { AgentKernelPlugin::new().activate(&activate_context).await });
    tokio::time::sleep(Duration::from_millis(200)).await;
    // 四端口未齐：执行服务不得发布（apply 等待依赖，fail-closed）。
    assert!(context.get::<AgentKernelLoopFactoryService>().is_err());
    assert!(context.get::<AgentKernelRuntimeService>().is_err());
    task.abort();
}
