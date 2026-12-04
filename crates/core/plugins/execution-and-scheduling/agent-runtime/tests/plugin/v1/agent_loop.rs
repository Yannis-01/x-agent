//! 验证 Kernel 的最小执行能力以及 Cordis 装配的代次约束。

#![cfg(feature = "cordis")]

use cordis_plugin_sdk::sdk::PropertyContextExt as _;
use cordis_plugin_sdk::{
    FiberHandle, FiberState, InjectSpec, Plugin, PluginRunContext, PreparedPlugin, Runtime, Service,
};
use core_contracts::{CallContext, ModelFailure, TurnState};
use std::{
    convert::Infallible,
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use codeagent_plugin_agent_runtime::v1::agent_loop::{
    Budget, EmptyToolGateway, Kernel, KernelContext, KernelLimits, KernelMessage,
    KernelModelProvider, KernelModelRequest, KernelOutcome, KernelPlugin, KernelPrerequisite,
    KernelService, KernelTextGateway, KernelTurnInput, ModelAction, ModelReply, ModelUsage,
    TurnMachine,
};

#[tokio::test]
async fn standalone_text_plugin_needs_only_the_selected_model_for_a_turn() {
    use codeagent_plugin_agent_runtime::v1::agent_loop::{TextKernelPlugin, TextKernelService};

    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let fiber = context
        .spawn(PreparedPlugin::prepare(TextKernelPlugin, ()).unwrap())
        .await
        .unwrap();
    assert_eq!(fiber.state().state, FiberState::Active);
    assert!(context.get::<KernelService>().is_err());

    let service = context
        .reflect()
        .get::<TextKernelService>(cordis_plugin_sdk::ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    assert_eq!(
        execute(service.kernel(&Model("纯文本")).unwrap()).await,
        "纯文本"
    );
    fiber.dispose().await.unwrap();
    assert!(service.kernel(&Model("已退役")).is_err());
}

#[tokio::test]
async fn minimal_core_and_plugin_use_the_same_injected_execution_ports() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let policy = context
        .spawn(PreparedPlugin::prepare(Publish::<Policy>::default(), ()).unwrap())
        .await
        .unwrap();
    let persistence = context
        .spawn(PreparedPlugin::prepare(Publish::<Persistence>::default(), ()).unwrap())
        .await
        .unwrap();
    let plugin = context
        .spawn(PreparedPlugin::prepare(KernelPlugin::<Policy, Persistence>::new(), ()).unwrap())
        .await
        .unwrap();

    // 独立内核和插件入口只接收本轮选中的能力，模型替换后无需重建 Fiber。
    assert_eq!(execute(Kernel::text_only(&Model("独立"))).await, "独立");
    let service = context.get::<KernelService>().unwrap();
    service
        .call_async(|service, _| async move {
            assert_eq!(
                execute(service.kernel(&Model("模型甲"), &EmptyToolGateway).unwrap()).await,
                "模型甲"
            );
            assert_eq!(
                execute(service.kernel(&Model("模型乙"), &EmptyToolGateway).unwrap()).await,
                "模型乙"
            );
        })
        .await
        .unwrap();
    assert_eq!(plugin.state().state, FiberState::Active);

    dispose_all([plugin, persistence, policy]).await;
}

#[tokio::test]
async fn required_services_and_retired_generations_gate_new_kernel_executions() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let plugin = context
        .spawn(PreparedPlugin::prepare(KernelPlugin::<Policy, Persistence>::new(), ()).unwrap())
        .await
        .unwrap();
    assert_eq!(plugin.state().state, FiberState::Pending);

    let policy = context
        .spawn(PreparedPlugin::prepare(Publish::<Policy>::default(), ()).unwrap())
        .await
        .unwrap();
    assert_eq!(plugin.ready().await.unwrap().state, FiberState::Pending);
    assert!(context.get::<KernelService>().is_err());

    let persistence = context
        .spawn(PreparedPlugin::prepare(Publish::<Persistence>::default(), ()).unwrap())
        .await
        .unwrap();
    assert_eq!(plugin.ready().await.unwrap().state, FiberState::Active);
    let old_kernel = context
        .reflect()
        .get::<KernelService>(cordis_plugin_sdk::ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    let old_policy = context.get::<Policy>().unwrap();
    assert!(old_kernel.is_available());

    // 策略代次拒收后，内核即使尚未收到发布撤回通知，也不能接纳新执行。
    old_policy
        .call(|policy, _| policy.0.store(false, Ordering::Release))
        .unwrap();
    assert!(
        old_kernel
            .kernel(&Model("拒绝"), &EmptyToolGateway)
            .is_err()
    );
    policy.dispose().await.unwrap();

    assert_eq!(plugin.ready().await.unwrap().state, FiberState::Pending);
    assert!(context.get::<KernelService>().is_err());
    assert!(
        old_kernel
            .kernel(&Model("已退役"), &EmptyToolGateway)
            .is_err()
    );

    let new_policy = context
        .spawn(PreparedPlugin::prepare(Publish::<Policy>::default(), ()).unwrap())
        .await
        .unwrap();
    assert_eq!(plugin.ready().await.unwrap().state, FiberState::Active);
    let new_kernel = context
        .reflect()
        .get::<KernelService>(cordis_plugin_sdk::ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    assert!(new_kernel.is_available());
    assert!(!old_kernel.is_available());

    dispose_all([plugin, persistence, new_policy]).await;
    assert!(!new_kernel.is_available());
}

async fn dispose_all<const N: usize>(handles: [FiberHandle; N]) {
    for handle in handles {
        handle.dispose().await.unwrap();
    }
}

async fn execute<P: KernelModelProvider, G: KernelTextGateway>(kernel: Kernel<'_, P, G>) -> String {
    let mut turn = TurnMachine::new("turn".into(), Budget::new(2, 0));
    turn.transition_path(&[TurnState::Admitted, TurnState::Running])
        .unwrap();
    let mut call = CallContext::new(
        "request".into(),
        "trace".into(),
        Instant::now() + Duration::from_secs(10),
        "owner".into(),
    );
    call.session_id = Some("session".into());
    call.turn_id = Some(turn.turn_id.clone());
    let outcome = kernel
        .run_turn(
            &mut turn,
            KernelTurnInput {
                messages: vec![KernelMessage::User("输入".into())],
            },
            &KernelContext {
                call,
                limits: KernelLimits::new(1024, 100, 100),
            },
        )
        .await
        .unwrap();
    let KernelOutcome::Completed { text, .. } = outcome else {
        panic!("纯文本执行应直接完成");
    };
    text
}

struct Model(&'static str);

impl KernelModelProvider for Model {
    async fn complete(
        &self,
        _: KernelModelRequest<'_>,
        _: CallContext,
    ) -> Result<ModelReply, ModelFailure> {
        Ok(ModelReply {
            action: ModelAction::Final(self.0.into()),
            usage: ModelUsage::default(),
        })
    }
}

struct Policy(AtomicBool);

impl Default for Policy {
    fn default() -> Self {
        Self(AtomicBool::new(true))
    }
}

impl Service for Policy {
    const NAME: &'static str = "tests.policy";
}

impl KernelPrerequisite for Policy {
    fn is_active(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

#[derive(Default)]
struct Persistence;

impl Service for Persistence {
    const NAME: &'static str = "tests.persistence";
}

struct Publish<S>(std::marker::PhantomData<fn() -> S>);

impl<S> Default for Publish<S> {
    fn default() -> Self {
        Self(std::marker::PhantomData)
    }
}

impl<S: Default + Service> Plugin for Publish<S> {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        S::NAME
    }

    fn prepare(&self, (): ()) -> Result<(), Infallible> {
        Ok(())
    }

    fn inject(&self, (): &()) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, context: PluginRunContext, (): &()) -> Result<(), io::Error> {
        context
            .provide(Arc::new(S::default()))
            .map_err(io::Error::other)?;
        Ok(())
    }
}
