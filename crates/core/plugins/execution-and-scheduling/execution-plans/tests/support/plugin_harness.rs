//! 插件装配的测试基座：在真实 Cordis 运行时上挂载 [`ExecutionPlansPlugin`]，用契约层的替身观察
//! 装配做了什么。
//!
//! 用例在挂载之前先调整“宿主能力”（缺哪个必需服务、有没有可选服务、评估器是什么），然后调用
//! [`PluginHarness::mount`]。断言落在三处：
//!
//! - **服务槽**：挂载之后业务接口是否发布、卸载之后是否撤下；
//! - **工具运行时替身**：登记、注销、排空的先后；
//! - **业务接口**：重新挂载之后进程内的状态是否清空。
//!
//! “必需服务缺席”用**空槽位**表达（[`Missing`]）：依赖门禁对空槽位放行，插件的 `apply` 才会
//! 真的读到“未发布”。直接不发布这个服务的话，插件会停在等待依赖上，`apply` 根本不运行——那是
//! 依赖门禁的行为，不是本插件的行为。
//!
//! 写法照 `agent-coordination/tests/plugin.rs` 的 `PluginHarness`。

use std::convert::Infallible;
use std::io;
use std::sync::Arc;
use std::time::Duration;

use codeagent_plugin_execution_plans::goal::evaluation::GoalEvaluator;
use codeagent_plugin_execution_plans::goal::service::{GoalService, GoalServiceHandle};
use codeagent_plugin_execution_plans::{ExecutionPlansConfig, ExecutionPlansPlugin, Factory};
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{
    Context, DisposeReport, FiberHandle, FiberState, InjectSpec, Plugin, PluginRunContext, Runtime,
    Service, ServiceVisibility,
};

use super::{
    FakeHttpServer, FakeRuntime, FakeSession, FakeSessionMeta, FakeSlashRegistry, FakeToolRuntime,
    meta_service, tool_runtime_service,
};

struct Provides<S: Service>(Arc<S>);

impl<S: Service> Plugin for Provides<S> {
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

    fn inject(&self, _input: &()) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, context: PluginRunContext, _input: &()) -> Result<(), io::Error> {
        context
            .provide(Arc::clone(&self.0))
            .map(|_| ())
            .map_err(|_| io::Error::other("a fake service could not be published"))
    }
}

/// 把服务槽登记为**空**的插件：注入声明被满足，但读取方拿到“未发布”。
///
/// 用它表达“必需服务缺席”：依赖门禁对空槽位放行，插件的 `apply` 才会真的读到“未发布”。只不
/// 发布这个服务的话，插件会停在等待依赖上，`apply` 根本不运行。写法照
/// `agent-coordination/tests/support/cordis.rs` 的 `ProvidesEmpty`。
pub struct ProvidesEmpty<S: Service>(std::marker::PhantomData<S>);

impl<S: Service> Default for ProvidesEmpty<S> {
    fn default() -> Self {
        Self(std::marker::PhantomData)
    }
}

impl<S: Service> Plugin for ProvidesEmpty<S> {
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

    fn inject(&self, _input: &()) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, context: PluginRunContext, _input: &()) -> Result<(), io::Error> {
        context
            .provide_optional::<S>(None)
            .map(|_| ())
            .map_err(|_| io::Error::other("the empty fake slot could not be published"))
    }
}

/// 发布一个已经构造好的服务，作为不依赖任何服务的插件。
pub async fn publish_service<S: Service>(host: &Runtime, service: Arc<S>) {
    host.context()
        .plugin(Provides(service), ())
        .await
        .expect("a fake service is published");
}

/// 把一个服务槽登记为空，作为不依赖任何服务的插件。
pub async fn publish_empty_slot<S: Service>(host: &Runtime) {
    host.context()
        .plugin(ProvidesEmpty::<S>::default(), ())
        .await
        .expect("an empty service slot is published");
}

/// 卸载等待的上限：足够宽松，只用来在对实现不满意时报错而不是挂住。
const WAIT_TIMEOUT: Duration = Duration::from_secs(5);

/// 一个必需服务缺席时，基座把它的服务槽登记为空。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Missing {
    /// 工具运行时的服务槽为空。
    ToolRuntime,
    /// 对话运行时的服务槽为空。
    AgentRuntime,
    /// 会话服务的服务槽为空。
    Session,
    /// 会话元数据服务的服务槽为空。
    SessionMeta,
}

/// 一次插件装配：替身、被挂载的插件和它们的句柄。
///
/// `new()` 只准备替身（不碰 Cordis）；[`PluginHarness::mount`] 在 tokio 上下文里创建运行时、挂载
/// 服务替身与被测插件。
pub struct PluginHarness {
    /// 工具运行时替身：记录登记、注销与排空。
    pub tools: FakeToolRuntime,
    /// 对话运行时替身：记录受理的输入。
    pub runtime: FakeRuntime,
    /// 会话消息替身：续推监听器从它读取证据。
    pub session: FakeSession,
    /// 会话元数据替身：目标保存在这里。
    pub meta: FakeSessionMeta,
    /// 斜杠命令注册表替身。
    pub slash_registry: FakeSlashRegistry,
    /// HTTP 服务替身。
    pub http_server: FakeHttpServer,
    /// 宿主铸造的工具授权：两个目标工具注册到它的根作用域下。
    pub authority: Arc<tool_execution_contracts::ToolAuthority>,
    /// 挂载时注入的评估器。为空时插件用基于模型调用的默认评估器。
    pub evaluator: Option<Arc<dyn GoalEvaluator>>,
    /// 缺席的那个必需服务；四个必需服务都在位时为空。
    pub missing: Option<Missing>,
    /// 是否发布模型服务。
    pub model_mounted: bool,
    /// 是否发布斜杠命令注册表。
    pub slash_registry_mounted: bool,
    /// 是否发布 HTTP 服务。
    pub http_server_mounted: bool,
    /// Cordis 运行时；必须在整个用例里存活，因此只持有，不读取。
    host: Option<Runtime>,
    /// 已挂载插件的代次句柄。
    fiber: Option<FiberHandle>,
}

impl Default for PluginHarness {
    fn default() -> Self {
        Self {
            tools: FakeToolRuntime::new(),
            runtime: FakeRuntime::new(),
            session: FakeSession::new(),
            meta: FakeSessionMeta::new(),
            slash_registry: FakeSlashRegistry::new(),
            http_server: FakeHttpServer::new(),
            authority: Arc::new(tool_execution_contracts::ToolAuthority::new()),
            evaluator: None,
            missing: None,
            model_mounted: true,
            slash_registry_mounted: true,
            http_server_mounted: true,
            host: None,
            fiber: None,
        }
    }
}

impl Missing {
    /// 这个服务的名字：装配失败时，框架的依赖缺失原因里带着它。
    pub fn service_name(self) -> &'static str {
        match self {
            Self::ToolRuntime => tool_execution_contracts::ToolRuntimeService::NAME,
            Self::AgentRuntime => {
                agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService::NAME
            }
            Self::Session => context_management_contracts::session::service::SessionService::NAME,
            Self::SessionMeta => {
                context_management_contracts::session::service::SessionMetaService::NAME
            }
        }
    }
}

impl PluginHarness {
    /// 准备替身；此时还没有 Cordis 运行时。四个必需服务和三个可选服务默认都在位。
    pub fn new() -> Self {
        Self::default()
    }

    /// 让指定的必需服务缺席（把它的服务槽登记为空）。
    pub fn without(mut self, missing: Missing) -> Self {
        self.missing = Some(missing);
        self
    }

    /// 让模型服务缺席。
    pub fn without_model(mut self) -> Self {
        self.model_mounted = false;
        self
    }

    /// 让斜杠命令注册表缺席。
    pub fn without_slash_registry(mut self) -> Self {
        self.slash_registry_mounted = false;
        self
    }

    /// 让 HTTP 服务缺席。
    pub fn without_http_server(mut self) -> Self {
        self.http_server_mounted = false;
        self
    }

    /// 让之后注册名为 `name` 的工具失败，用来表达“工具运行时拒绝了这次注册”。
    pub fn refuse_tool(&mut self, name: &str) -> &mut Self {
        self.tools.refuse_tool(name);
        self
    }

    /// 让插件用这个评估器，而不是基于模型调用的默认评估器。
    pub fn with_evaluator(mut self, evaluator: Arc<dyn GoalEvaluator>) -> Self {
        self.evaluator = Some(evaluator);
        self
    }

    /// 使用给定的元数据替身（需要预置目标，或者观察它的写入次数时使用）。
    pub fn with_meta(mut self, meta: FakeSessionMeta) -> Self {
        self.meta = meta;
        self
    }

    /// Cordis 宿主。用例在挂载之前向它发布额外的服务，或者捕获一个运行上下文。
    ///
    /// 只能在 [`Self::mount`] 已经调用过之后使用：宿主在挂载时创建。
    pub fn runtime(&self) -> &Runtime {
        self.host.as_ref().expect("the harness is mounted")
    }

    /// 挂载替身服务与被测插件。
    ///
    /// `Factory::activate` 等到组件就绪才返回：装配成功时代次处于活动状态，这里返回它的句柄；
    /// 装配失败时 `activate` 返回错误，错误里带着插件给出的失败原因。要断言装配成功的用例用
    /// [`Self::mount_or_panic`]，要断言装配失败的用例用 [`Self::mount_failure`]。
    pub async fn mount(&mut self) -> std::io::Result<FiberHandle> {
        let host = Runtime::new(tokio::runtime::Handle::current());
        // 四个必需服务：缺席的那个只把服务槽登记为空，其余照常发布。
        if self.missing == Some(Missing::ToolRuntime) {
            publish_empty_slot::<tool_execution_contracts::ToolRuntimeService>(&host).await;
        } else {
            publish_service(&host, tool_runtime_service(self.tools.clone())).await;
        }
        if self.missing == Some(Missing::AgentRuntime) {
            publish_empty_slot::<
                agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService,
            >(&host)
            .await;
        } else {
            publish_service(&host, self.runtime.service()).await;
        }
        if self.missing == Some(Missing::Session) {
            publish_empty_slot::<context_management_contracts::session::service::SessionService>(
                &host,
            )
            .await;
        } else {
            publish_service(&host, self.session.service()).await;
        }
        if self.missing == Some(Missing::SessionMeta) {
            publish_empty_slot::<context_management_contracts::session::service::SessionMetaService>(&host)
                .await;
        } else {
            publish_service(&host, meta_service(self.meta.clone())).await;
        }
        // 三个可选服务：缺席时对应的入口或能力不登记，插件照常激活。
        if self.model_mounted {
            publish_model(&host).await;
        }
        if self.slash_registry_mounted {
            publish_service(&host, self.slash_registry.service()).await;
        }
        if self.http_server_mounted {
            self.http_server.publish(&host).await;
        }
        // 被测插件。装配失败时 `activate` 返回错误，错误里带着插件给出的失败原因，没有可以保留
        // 的代次句柄；装配成功时代次处于活动状态。
        let mounted = Factory
            .activate(
                &host.context(),
                ExecutionPlansPlugin,
                ExecutionPlansConfig {
                    tool_authority: Arc::clone(&self.authority),
                    evaluator: self.evaluator.clone(),
                },
            )
            .await;
        self.host = Some(host);
        match mounted {
            Ok(activation) => {
                let fiber = activation.fiber().clone();
                self.fiber = Some(fiber.clone());
                // `Activation` 被丢弃时不会卸载插件（卸载要显式调用它的 `deactivate`），所以这里
                // 直接放掉它；代次句柄已经留在基座里。
                Ok(fiber)
            }
            Err(error) => Err(error),
        }
    }

    /// 挂载并要求装配成功，返回代次句柄。
    pub async fn mount_or_panic(&mut self) -> FiberHandle {
        self.mount().await.expect("the plugin is mounted")
    }

    /// 挂载并返回装配失败的原因；装配成功时返回 `None`。
    pub async fn mount_failure(&mut self) -> Option<String> {
        self.mount().await.err().map(|error| error.to_string())
    }

    /// 发布后的业务接口；没有发布时 `None`。
    ///
    /// 从宿主的服务目录里读取，不保留租约：退役会等到提供方的所有租约都释放，基座不能占着它。
    pub fn published_goal_service(&self) -> Option<Arc<GoalServiceHandle>> {
        self.context()
            .reflect()
            .get::<GoalServiceHandle>(ServiceVisibility::Published)
            .expect("the reflection lookup succeeds")
    }

    /// 发布后的业务接口里的 goal 业务接口；用例的常规入口。
    pub fn service(&self) -> Arc<GoalService> {
        Arc::clone(
            &self
                .published_goal_service()
                .expect("the goal service is published")
                .0,
        )
    }

    /// 卸载被测插件，返回 Cordis 的清理报告。
    pub async fn dispose(&mut self) -> DisposeReport {
        let fiber = self.fiber.take().expect("the plugin is mounted");
        tokio::time::timeout(WAIT_TIMEOUT, fiber.dispose())
            .await
            .expect("the plugin is unmounted")
            .expect("the fiber disposes without an error")
    }

    /// 当前在册的工具名，按字典序排列。
    pub fn active_tool_names(&self) -> Vec<String> {
        let mut names = self.tools.active_names();
        names.sort_unstable();
        names
    }

    /// 宿主的运行时上下文（根视图）。
    pub fn context(&self) -> Context {
        self.host
            .as_ref()
            .expect("the harness is mounted")
            .context()
    }
}

/// 发布一份模型服务。
///
/// 模型服务是可选依赖，插件装配时不调用它（评估器只在 Run 结束后才调用模型）。这里发布一份不能
/// 真正回答的替身：它只让“模型服务在位”这件事成立，被调用时按“调用失败”回答。
async fn publish_model(host: &Runtime) {
    use model_access_contracts::inference::{
        LlmRuntimeApi, ModelContextWindow, ModelTargetOptions, PrepareCallOptions, PreparedCall,
        ProtocolCodec, ProtocolProfile,
    };
    use model_access_contracts::{LlmRuntimeBinder, LlmRuntimeService};

    /// 一个不回答任何调用的模型：它只表达“模型服务在位”。
    struct Unresponsive;

    impl LlmRuntimeApi for Unresponsive {
        fn prepare_call(
            &self,
            _options: Option<PrepareCallOptions>,
            _signal: Option<core_contracts::CancellationToken>,
        ) -> model_access_contracts::inference::RuntimeFuture<'_, PreparedCall> {
            unreachable!("the plugin assembly never calls the model")
        }

        fn model_context_window(
            &self,
            _target: Option<ModelTargetOptions>,
        ) -> model_access_contracts::inference::RuntimeFuture<'_, ModelContextWindow> {
            unreachable!("the plugin assembly never queries the model")
        }

        fn register_codec(
            &self,
            _profile: ProtocolProfile,
            _codec: Arc<dyn ProtocolCodec>,
        ) -> Result<
            model_access_contracts::inference::CodecHandle,
            model_access_contracts::inference::CoreError,
        > {
            unreachable!("the plugin assembly never registers a codec")
        }
    }

    struct Binder;

    impl LlmRuntimeBinder for Binder {
        fn bind<'a>(
            &'a self,
            _context: core_contracts::CallContext,
            _routes: Option<&'a core_contracts::ModelRouteScope>,
        ) -> Result<Box<dyn LlmRuntimeApi + 'a>, model_access_contracts::inference::CoreError>
        {
            Ok(Box::new(Unresponsive))
        }
    }

    publish_service(&host, Arc::new(LlmRuntimeService::new(Binder))).await;
}
