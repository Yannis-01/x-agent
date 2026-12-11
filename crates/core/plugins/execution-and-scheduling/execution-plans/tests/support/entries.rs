//! 两个入口服务的替身：斜杠命令注册表和 HTTP 服务。
//!
//! 被测插件在装配时登记 `/goal` 命令和目标的 HTTP 路由。这两条入口各自依赖一个服务，真实的
//! 服务属于别的插件的实现，被测插件的测试不能依赖它们。这里给出最小的替身，它们只回答这
//! 几个问题：
//!
//! - [`FakeSlashRegistry`]：登记了哪些命令，按名称执行一条命令时得到什么。
//! - [`FakeHttpServer`]：登记了哪些路由（方法与路径），向其中一条路由发请求时得到什么响应。
//!
//! 两者都可以用 `publish` 包装成插件，发布到宿主上，写法与 `harness.rs` 的 `ProvidesSessionMeta`
//! 相同。`FakeSlashRegistry` 可 `Clone`，克隆共享同一份状态；`FakeHttpServer` 靠内部共享的句柄。

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use agent_plugin_http::{HttpMount, HttpRegistrar, Method};
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use axum::{Router, body::Body, extract::Request, response::Response};
use context_management_contracts::BoxFuture;
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Runtime, Service};
use core_runtime_services::http_server::{HttpServer, HttpServerService};
use skill_command_contracts::{
    SlashCommandContext, SlashCommandDescriptor, SlashCommandError, SlashCommandHandler,
    SlashCommandOrigin, SlashCommandRegistryBackend, SlashCommandRegistryService,
    SlashCommandResult,
};
use tower::ServiceExt;

/// 斜杠命令注册表的替身。
#[derive(Clone, Default)]
pub struct FakeSlashRegistry {
    /// 共享状态；克隆只复制这个 `Arc`。
    state: Arc<Mutex<RegistryState>>,
}

#[derive(Default)]
struct RegistryState {
    /// 名称 → 描述与处理器。
    commands: BTreeMap<String, (String, Arc<dyn SlashCommandHandler>)>,
}

impl FakeSlashRegistry {
    /// 构造一个还没有登记任何命令的替身。
    pub fn new() -> Self {
        Self::default()
    }

    /// 当前登记着的命令名称，按字典序排列。
    pub fn names(&self) -> Vec<String> {
        self.lock().commands.keys().cloned().collect()
    }

    /// 名称为 `name` 的命令的描述；没有登记时为空。
    pub fn description(&self, name: &str) -> Option<String> {
        self.lock()
            .commands
            .get(name)
            .map(|(description, _)| description.clone())
    }

    /// 按名称执行一条命令。
    pub async fn dispatch<'a>(
        &'a self,
        name: &'a str,
        raw_args: &'a str,
        context: &'a SlashCommandContext<'a>,
    ) -> Result<SlashCommandResult, SlashCommandError> {
        let handler = self
            .lock()
            .commands
            .get(name)
            .map(|(_, handler)| Arc::clone(handler))
            .ok_or_else(|| SlashCommandError::Unknown(name.to_owned()))?;
        handler.execute(raw_args, context).await
    }

    /// 预先登记一个名为 `name` 的命令（处理器不做事）。
    ///
    /// 用来表达“这个名称已经被别的实现占用”：之后插件登记同名命令时返回冲突
    /// （`SlashCommandError::Conflict`）。
    pub fn preregister(&self, name: &str) {
        self.register_as(
            name,
            "",
            &[],
            SlashCommandOrigin::Other,
            Arc::new(NoopHandler),
        )
        .expect("a name that is free is preregistered");
    }

    /// 把这个替身包装成真实的注册表服务句柄。
    pub fn service(&self) -> Arc<SlashCommandRegistryService> {
        Arc::new(SlashCommandRegistryService::new(self.clone()))
    }

    /// 把这个替身发布到宿主上，作为一个不依赖任何服务的插件。
    pub async fn publish(&self, host: &Runtime) {
        host.context()
            .plugin(ProvidesSlashRegistry(self.service()), ())
            .await
            .expect("the fake slash command registry is published");
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, RegistryState> {
        self.state
            .lock()
            .expect("the fake slash registry lock is not poisoned")
    }
}

impl SlashCommandRegistryBackend for FakeSlashRegistry {
    fn register_as(
        &self,
        name: &str,
        description: &str,
        _aliases: &[&str],
        origin: SlashCommandOrigin,
        handler: Arc<dyn SlashCommandHandler>,
    ) -> Result<u64, SlashCommandError> {
        let mut state = self.lock();
        if state.commands.contains_key(name) {
            return Err(SlashCommandError::Conflict(name.to_owned()));
        }
        // 替身不区分来源；只有一个插件会在这里登记命令。
        let _ = origin;
        state
            .commands
            .insert(name.to_owned(), (description.to_owned(), handler));
        Ok(1)
    }

    fn unregister(&self, name: &str, _aliases: &[String], _generation: u64) {
        self.lock().commands.remove(name);
    }

    fn update_description(&self, name: &str, _generation: u64, description: &str) -> bool {
        match self.lock().commands.get_mut(name) {
            Some((current, _)) => {
                *current = description.to_owned();
                true
            }
            None => false,
        }
    }

    fn retire(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        self.lock().commands.clear();
        Box::pin(async {})
    }

    fn list(&self) -> Vec<SlashCommandDescriptor> {
        self.lock()
            .commands
            .iter()
            .map(|(name, (description, _))| SlashCommandDescriptor {
                name: name.clone(),
                description: description.clone(),
                aliases: Vec::new(),
                origin: SlashCommandOrigin::Other,
            })
            .collect()
    }

    fn dispatch<'a>(
        &'a self,
        name: &'a str,
        raw_args: &'a str,
        context: &'a SlashCommandContext<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<SlashCommandResult, SlashCommandError>> + Send + 'a>>
    {
        Box::pin(FakeSlashRegistry::dispatch(self, name, raw_args, context))
    }
}

/// 预置命令使用的处理器：它不应该被调用，被调用时按“未知命令”回答。
struct NoopHandler;

impl SlashCommandHandler for NoopHandler {
    fn execute<'a>(
        &'a self,
        _raw_args: &'a str,
        _context: &'a SlashCommandContext<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<SlashCommandResult, SlashCommandError>> + Send + 'a>>
    {
        Box::pin(async { Err(SlashCommandError::Unknown(String::new())) })
    }
}

/// 发布一份 Agent Runtime 服务替身的插件，写法与 [`ProvidesSessionMeta`]（`harness.rs`）相同。
///
/// 基座和插件测试都发布运行时替身，所以它放在这里，由两边共用。
pub struct ProvidesAgentRuntime(pub Arc<AgentRuntimeService>);

impl Plugin for ProvidesAgentRuntime {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        AgentRuntimeService::NAME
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
            .map_err(|_| io::Error::other("the fake agent runtime could not be published"))
    }
}

/// 发布一份斜杠命令注册表替身的插件，写法照 `ProvidesSessionMeta`。
pub struct ProvidesSlashRegistry(pub Arc<SlashCommandRegistryService>);

impl Plugin for ProvidesSlashRegistry {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        SlashCommandRegistryService::NAME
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
            .map_err(|_| io::Error::other("the fake slash registry could not be published"))
    }
}

/// HTTP 服务的替身：记录登记过的路由，并把请求交给匹配的那一条。
#[derive(Clone, Default)]
pub struct FakeHttpServer {
    /// 共享状态；克隆只复制这个 `Arc`。
    routes: Arc<Mutex<BTreeMap<(Method, String), Router>>>,
    /// 为真时 `registrar` 返回错误：模拟 HTTP 服务拒绝登记路由（例如它的路由表已经关闭）。
    refuse_routes: Arc<AtomicBool>,
}

impl FakeHttpServer {
    /// 构造一个还没有登记任何路由的替身。
    pub fn new() -> Self {
        Self::default()
    }

    /// 当前登记着的 `(方法, 路径)`，按字典序排列。
    pub fn routes(&self) -> Vec<(Method, String)> {
        self.lock().keys().cloned().collect()
    }

    /// 向替身发一个请求，返回处理器的响应。
    ///
    /// 请求的方法与路径匹配哪条路由由路由表按路径模板决定，与真实的服务器相同。没有匹配的路由
    /// 时响应的状态码是 404。
    pub async fn send(&self, request: Request<Body>) -> Response {
        let method = request.method().clone();
        // 每条登记的路由各自带路径模板。取出用这个方法登记的路由并合并，之后才发请求：不在
        // 持有锁的时候执行处理器。
        let router = self
            .lock()
            .iter()
            .filter(|((registered, _), _)| *registered == method)
            .fold(Router::new(), |merged, (_, route)| {
                merged.merge(route.clone())
            });
        // 路由表的错误类型是“不会失败”，所以这里不可能得到错误。
        router
            .oneshot(request)
            .await
            .expect("an infallible route always answers")
    }

    /// 之后的 `registrar` 返回一个错误：插件登记路由时失败。
    pub fn refuse_routes(&self) {
        self.refuse_routes.store(true, Ordering::SeqCst);
    }

    /// 把这个替身发布到宿主上，作为一个不依赖任何服务的插件。
    pub async fn publish(&self, host: &Runtime) {
        let server: Arc<dyn HttpServer> = Arc::new(self.clone());
        host.context()
            .plugin(ProvidesHttpServer(server), ())
            .await
            .expect("the fake HTTP server is published");
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<(Method, String), Router>> {
        self.routes
            .lock()
            .expect("the fake HTTP server lock is not poisoned")
    }
}

impl HttpServer for FakeHttpServer {
    /// 替身不监听端口：这个方法不应被调用。
    fn local_addr(&self) -> io::Result<std::net::SocketAddr> {
        Err(io::Error::other("the fake HTTP server does not listen"))
    }

    /// 替身不监听端口：这个方法不应被调用。
    fn listener_lease(&self) -> io::Result<Arc<std::net::TcpListener>> {
        Err(io::Error::other("the fake HTTP server does not listen"))
    }

    /// 构造一个把路由记在替身里的注册器。开关打开时返回错误，代替构造。
    fn registrar(&self) -> io::Result<(HttpRegistrar, HttpMount)> {
        if self.refuse_routes.load(Ordering::SeqCst) {
            return Err(io::Error::other(
                "the fake HTTP server was scripted to refuse route registration",
            ));
        }
        let routes = Arc::clone(&self.routes);
        let registrar = HttpRegistrar::new(
            move |_ctx: &PluginRunContext, method: Method, path: &str, router: Router| {
                routes
                    .lock()
                    .expect("the fake HTTP server lock is not poisoned")
                    .insert((method, path.to_owned()), router);
                Ok(())
            },
        );
        Ok((registrar, HttpMount::default()))
    }

    /// 替身不组装宿主的访问中间件：原样返回。
    fn with_plugin_routes(self: Arc<Self>, router: Router) -> Router {
        router
    }

    /// 替身不监听端口：这个方法不应被调用。
    fn serve(
        &self,
        _router: Router,
        _stop: BoxFuture<'static, ()>,
    ) -> BoxFuture<'_, io::Result<()>> {
        Box::pin(async { Err(io::Error::other("the fake HTTP server does not listen")) })
    }
}

/// 发布一份 HTTP 服务替身的插件，写法照 `ProvidesSessionMeta`。
///
/// 它持有服务器的共享句柄，而不是 `HttpServerService` 本身：后者没有克隆实现，发布时才包装它。
pub struct ProvidesHttpServer(pub Arc<dyn HttpServer>);

impl Plugin for ProvidesHttpServer {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        HttpServerService::NAME
    }

    fn prepare(&self, (): ()) -> Result<(), Infallible> {
        Ok(())
    }

    fn inject(&self, _input: &()) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, context: PluginRunContext, _input: &()) -> Result<(), io::Error> {
        context
            .provide(Arc::new(HttpServerService(Arc::clone(&self.0))))
            .map(|_| ())
            .map_err(|_| io::Error::other("the fake HTTP server could not be published"))
    }
}
