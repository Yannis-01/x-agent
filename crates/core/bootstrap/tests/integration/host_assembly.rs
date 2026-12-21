//! 宿主装配扩展的启动时机、服务可见性与失败回收。

use codeagent_plugin_configuration_and_feature_flags::Profile;
use configuration_and_feature_flags_contracts::services::feature_flags::{
    AttributeBackend, AttributeCollector, AttributeStore, FeatureAttributes, FeatureEvaluation,
    FeatureFlagBackend, FeatureFlagSdk, FeatureRegistry, FeatureRegistryBackend, FeatureSource,
    OverrideBackend, OverrideLevel, OverrideStore, UnknownFeatureAttribute,
};
use cordis_rs::{
    FiberState, InjectSpec, InternalStatus, Listener, ListenerOptions, Plugin, PluginRunContext,
    Service, StatusChange,
};
use core_assembly::{Batch, PlanEntry};
use core_bootstrap::{AssemblyContext, HostAssembly, HostMount, LocalService};
use core_contracts::PluginId;
use skill_command_contracts::SkillCatalogService;
use std::{
    collections::BTreeSet,
    convert::Infallible,
    future::Future,
    io,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::{oneshot, watch},
    time::timeout,
};
use tool_execution_contracts::{ToolAccessPolicy, ToolCatalog, ToolName, ToolRuntimeService};

const PROVIDER_ID: &str = "test.host-assembly.provider";
const CONSUMER_ID: &str = "test.host-assembly.consumer";
const REPLACEMENT_SKILL_CATALOG_NAME: &str = "test.host-assembly.replacement-skill-catalog";
const REPLACEMENT_FEATURE_FLAGS_NAME: &str = "test.host-assembly.replacement-feature-flags";
const REPLACEMENT_SESSION_CONTROLLER_NAME: &str =
    "test.host-assembly.replacement-session-controller";
const REPLACEMENT_FLAG: &str = "test.host-assembly.replacement-flag";
const DEADLINE: Duration = Duration::from_secs(120);

struct TestService;

impl Service for TestService {
    const NAME: &'static str = PROVIDER_ID;
}

struct ProviderPlugin;

impl Plugin for ProviderPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        PROVIDER_ID
    }

    fn prepare(&self, _: ()) -> Result<(), Infallible> {
        Ok(())
    }

    async fn apply(&self, ctx: PluginRunContext, _: &()) -> io::Result<()> {
        ctx.provide(Arc::new(TestService))
            .map_err(io::Error::other)?;
        Ok(())
    }
}

struct ConsumerPlugin {
    resolved: Arc<AtomicBool>,
}

impl Plugin for ConsumerPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        CONSUMER_ID
    }

    fn prepare(&self, _: ()) -> Result<(), Infallible> {
        Ok(())
    }

    fn inject(&self, _: &()) -> InjectSpec {
        InjectSpec::none().require::<TestService>()
    }

    async fn apply(&self, ctx: PluginRunContext, _: &()) -> io::Result<()> {
        ctx.get::<TestService>().map_err(io::Error::other)?;
        self.resolved.store(true, Ordering::SeqCst);
        Ok(())
    }
}

struct MountProvider {
    order: Arc<Mutex<Vec<&'static str>>>,
}

impl HostMount for MountProvider {
    fn mount<'a>(
        self: Box<Self>,
        context: &'a mut AssemblyContext<'_>,
    ) -> Pin<Box<dyn Future<Output = io::Result<()>> + Send + 'a>> {
        Box::pin(async move {
            self.order.lock().unwrap().push("pre");
            let handle = context
                .mount(PluginId::from(PROVIDER_ID), ProviderPlugin, ())
                .await?;
            handle.ready().await.map_err(io::Error::other)?;
            Ok(())
        })
    }
}

struct ConsumeProvider {
    order: Arc<Mutex<Vec<&'static str>>>,
    resolved: Arc<AtomicBool>,
}

impl HostMount for ConsumeProvider {
    fn mount<'a>(
        self: Box<Self>,
        context: &'a mut AssemblyContext<'_>,
    ) -> Pin<Box<dyn Future<Output = io::Result<()>> + Send + 'a>> {
        Box::pin(async move {
            self.order.lock().unwrap().push("post");
            let handle = context
                .mount(
                    PluginId::from(CONSUMER_ID),
                    ConsumerPlugin {
                        resolved: self.resolved.clone(),
                    },
                    (),
                )
                .await?;
            handle.ready().await.map_err(io::Error::other)?;
            assert!(self.resolved.load(Ordering::SeqCst));
            Ok(())
        })
    }
}

struct FailPre;

impl HostMount for FailPre {
    fn mount<'a>(
        self: Box<Self>,
        _context: &'a mut AssemblyContext<'_>,
    ) -> Pin<Box<dyn Future<Output = io::Result<()>> + Send + 'a>> {
        Box::pin(async move { Err(io::Error::other("host pre-assembly failed")) })
    }
}

struct ObserveToolRuntime {
    order: Arc<Mutex<Vec<&'static str>>>,
    label: &'static str,
    expected: bool,
}

impl HostMount for ObserveToolRuntime {
    fn mount<'a>(
        self: Box<Self>,
        context: &'a mut AssemblyContext<'_>,
    ) -> Pin<Box<dyn Future<Output = io::Result<()>> + Send + 'a>> {
        Box::pin(async move {
            self.order.lock().unwrap().push(self.label);
            assert_eq!(
                context
                    .get::<tool_execution_contracts::ToolRuntimeService>()
                    .is_ok(),
                self.expected,
                "unexpected tool runtime state at {}",
                self.label
            );
            Ok(())
        })
    }
}

struct NoopMount;

impl HostMount for NoopMount {
    fn mount<'a>(
        self: Box<Self>,
        _context: &'a mut AssemblyContext<'_>,
    ) -> Pin<Box<dyn Future<Output = io::Result<()>> + Send + 'a>> {
        Box::pin(async move { Ok(()) })
    }
}

struct ReplacementSkillCatalog;

impl Plugin for ReplacementSkillCatalog {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        REPLACEMENT_SKILL_CATALOG_NAME
    }

    fn prepare(&self, _: ()) -> Result<(), Infallible> {
        Ok(())
    }

    async fn apply(&self, _: PluginRunContext, _: &()) -> io::Result<()> {
        Ok(())
    }
}

struct MountReplacementSkillCatalog;

impl HostMount for MountReplacementSkillCatalog {
    fn mount<'a>(
        self: Box<Self>,
        context: &'a mut AssemblyContext<'_>,
    ) -> Pin<Box<dyn Future<Output = io::Result<()>> + Send + 'a>> {
        Box::pin(async move {
            let handle = context
                .mount(
                    PluginId::from(SkillCatalogService::NAME),
                    ReplacementSkillCatalog,
                    (),
                )
                .await?;
            handle.ready().await.map_err(io::Error::other)?;
            Ok(())
        })
    }
}

struct ReplacementFeatureFlags;

impl FeatureFlagBackend for ReplacementFeatureFlags {
    fn evaluate(&self, key: &str, _: &FeatureAttributes) -> Option<FeatureEvaluation> {
        (key == REPLACEMENT_FLAG).then(|| {
            FeatureEvaluation::new(
                serde_json::Value::Bool(true),
                FeatureSource::Override(OverrideLevel::Process),
            )
        })
    }

    fn subscribe(&self) -> watch::Receiver<u64> {
        watch::channel(0).1
    }
}

struct NoopOverrides;

impl OverrideBackend for NoopOverrides {
    fn set(&self, _: &str, _: serde_json::Value, _: OverrideLevel) {}

    fn clear(&self, _: &str, _: OverrideLevel) {}
}

struct NoopAttributes;

impl AttributeBackend for NoopAttributes {
    fn set_attribute(&self, _: &str, _: serde_json::Value) {}

    fn delete_attribute(&self, _: &str) {}

    fn register_attribute_collector(&self, _: &str, _: AttributeCollector) {}

    fn unregister_attribute_collector(&self, _: &str) {}

    fn get_attribute_key(&self, name: &str) -> Result<&'static str, UnknownFeatureAttribute> {
        Err(UnknownFeatureAttribute(name.to_owned()))
    }
}

struct NoopFeatureRegistry;

impl FeatureRegistryBackend for NoopFeatureRegistry {
    fn register_feature(&self, _: &str, _: serde_json::Value) {}

    fn unregister_feature(&self, _: &str) {}
}

struct ReplacementFeatureFlagsPlugin;

impl Plugin for ReplacementFeatureFlagsPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        REPLACEMENT_FEATURE_FLAGS_NAME
    }

    fn prepare(&self, _: ()) -> Result<(), Infallible> {
        Ok(())
    }

    async fn apply(&self, ctx: PluginRunContext, _: &()) -> io::Result<()> {
        ctx.provide(Arc::new(FeatureFlagSdk::new(Arc::new(
            ReplacementFeatureFlags,
        ))))
        .map_err(io::Error::other)?;
        ctx.provide(Arc::new(OverrideStore::new(Arc::new(NoopOverrides))))
            .map_err(io::Error::other)?;
        ctx.provide(Arc::new(AttributeStore::new(Arc::new(NoopAttributes))))
            .map_err(io::Error::other)?;
        ctx.provide(Arc::new(FeatureRegistry::new(Arc::new(
            NoopFeatureRegistry,
        ))))
        .map_err(io::Error::other)?;
        Ok(())
    }
}

struct MountReplacementFeatureFlags(Arc<std::sync::atomic::AtomicUsize>);

impl HostMount for MountReplacementFeatureFlags {
    fn mount<'a>(
        self: Box<Self>,
        context: &'a mut AssemblyContext<'_>,
    ) -> Pin<Box<dyn Future<Output = io::Result<()>> + Send + 'a>> {
        Box::pin(async move {
            self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let handle = context
                .mount(
                    PluginId::from(FeatureFlagSdk::NAME),
                    ReplacementFeatureFlagsPlugin,
                    (),
                )
                .await?;
            handle.ready().await.map_err(io::Error::other)?;
            Ok(())
        })
    }
}

struct ReplacementSessionController;

impl Plugin for ReplacementSessionController {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        REPLACEMENT_SESSION_CONTROLLER_NAME
    }

    fn prepare(&self, _: ()) -> Result<(), Infallible> {
        Ok(())
    }

    async fn apply(&self, _: PluginRunContext, _: &()) -> io::Result<()> {
        Ok(())
    }
}

struct MountReplacementSessionController;

impl HostMount for MountReplacementSessionController {
    fn mount<'a>(
        self: Box<Self>,
        context: &'a mut AssemblyContext<'_>,
    ) -> Pin<Box<dyn Future<Output = io::Result<()>> + Send + 'a>> {
        Box::pin(async move {
            let handle = context
                .mount(
                    PluginId::from(codeagent_plugin_session_controller::PLUGIN_ID),
                    ReplacementSessionController,
                    (),
                )
                .await?;
            handle.ready().await.map_err(io::Error::other)?;
            Ok(())
        })
    }
}

async fn health_ready(address: std::net::SocketAddr) -> io::Result<bool> {
    let mut stream = TcpStream::connect(address).await?;
    stream
        .write_all(
            format!("GET /health HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )
        .await?;
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await?;
    let response = String::from_utf8_lossy(&response);
    let (headers, body) = response
        .split_once("\r\n\r\n")
        .ok_or_else(|| io::Error::other("incomplete health response"))?;
    Ok(headers.starts_with("HTTP/1.1 200")
        && serde_json::from_str::<serde_json::Value>(body)
            .ok()
            .and_then(|value| value.get("status")?.as_str().map(str::to_owned))
            .is_some_and(|status| status == "ready"))
}

async fn wait_until_ready(address: std::net::SocketAddr) {
    let deadline = tokio::time::Instant::now() + DEADLINE;
    loop {
        match timeout(Duration::from_secs(5), health_ready(address)).await {
            Ok(Ok(true)) => return,
            _ => {}
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "server did not start serving within {DEADLINE:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test]
async fn pre_assembly_provider_is_resolvable_in_post_and_service_serves() {
    let data_dir = tempfile::tempdir().unwrap();
    let order = Arc::new(Mutex::new(Vec::new()));
    let resolved = Arc::new(AtomicBool::new(false));
    let assembly = HostAssembly::default()
        .with_pre_assembly(MountProvider {
            order: order.clone(),
        })
        .with_post_assembly(ConsumeProvider {
            order: order.clone(),
            resolved: resolved.clone(),
        });

    let service = LocalService::open_with_assembly(
        &data_dir.path().canonicalize().unwrap(),
        "127.0.0.1:0".parse().unwrap(),
        "local-test-token",
        &Profile::default(),
        assembly,
    )
    .await
    .unwrap();

    // 两个钩子都在 open 返回前执行，且 pre 先于 post。
    assert_eq!(*order.lock().unwrap(), vec!["pre", "post"]);
    assert!(resolved.load(Ordering::SeqCst));
    service.serve_until(std::future::ready(())).await.unwrap();
}

#[tokio::test]
async fn pre_assembly_failure_releases_the_listener() {
    let data_dir = tempfile::tempdir().unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);

    let error = LocalService::open_with_assembly(
        &data_dir.path().canonicalize().unwrap(),
        addr,
        "local-test-token",
        &Profile::default(),
        HostAssembly::default().with_pre_assembly(FailPre),
    )
    .await
    .err()
    .expect("pre-assembly failure must abort startup");
    assert_eq!(error.kind(), io::ErrorKind::Other);

    std::net::TcpListener::bind(addr).expect("startup failure must release the listener");
}

#[tokio::test]
async fn mount_entries_run_in_plan_order() {
    let data_dir = tempfile::tempdir().unwrap();
    let order = Arc::new(Mutex::new(Vec::new()));
    let assembly = HostAssembly::default()
        .with_mount(
            PlanEntry::new("test.host-assembly.before-default", Batch::Domain)
                .requires("bootstrap.core"),
            ObserveToolRuntime {
                order: order.clone(),
                label: "before-default",
                expected: false,
            },
        )
        .with_mount(
            PlanEntry::new("test.host-assembly.after-default", Batch::Orchestration)
                .requires("bootstrap.default"),
            ObserveToolRuntime {
                order: order.clone(),
                label: "after-default",
                expected: true,
            },
        );

    let service = LocalService::open_with_assembly(
        &data_dir.path().canonicalize().unwrap(),
        "127.0.0.1:0".parse().unwrap(),
        "local-test-token",
        &Profile::default(),
        assembly,
    )
    .await
    .unwrap();

    // 依赖 bootstrap.core 的条目先于默认装配，依赖 bootstrap.default 的条目在其后。
    assert_eq!(
        *order.lock().unwrap(),
        vec!["before-default", "after-default"]
    );
    service.serve_until(std::future::ready(())).await.unwrap();
}

#[tokio::test]
async fn missing_required_service_fails_startup() {
    let data_dir = tempfile::tempdir().unwrap();
    let error = LocalService::open_with_assembly(
        &data_dir.path().canonicalize().unwrap(),
        "127.0.0.1:0".parse().unwrap(),
        "local-test-token",
        &Profile::default(),
        HostAssembly::default().with_mount(
            PlanEntry::new("test.host-assembly.missing-provider", Batch::Domain)
                .requires("test.host-assembly.missing-service"),
            NoopMount,
        ),
    )
    .await
    .err()
    .expect("a missing provider must abort startup");

    let message = error.to_string();
    assert!(message.contains("test.host-assembly.missing-provider"));
    assert!(message.contains("test.host-assembly.missing-service"));
}

/// The two tools the default skill plugin registers, as `runtime` lists them for
/// a caller of the root scope.
fn registered_skill_tool_names(
    runtime: &std::sync::Arc<ToolRuntimeService>,
    authority: &std::sync::Arc<tool_execution_contracts::ToolAuthority>,
) -> Vec<&'static str> {
    let caller = authority
        .caller("host-assembly".into(), "session".into(), Vec::new())
        .unwrap();
    let access =
        ToolAccessPolicy::new(caller, authority.root_scope(), None, Default::default()).unwrap();
    ["Skill", "skill_search"]
        .into_iter()
        .filter(|name| {
            runtime
                .lookup(&ToolName::new(*name).unwrap(), &access)
                .unwrap()
                .is_some()
        })
        .collect()
}

#[tokio::test]
async fn replacement_mounts_host_skill_implementation_at_default_id() {
    let default_dir = tempfile::tempdir().unwrap();
    let default_service = LocalService::open(
        &default_dir.path().canonicalize().unwrap(),
        "127.0.0.1:0".parse().unwrap(),
        "host-assembly-default-token",
    )
    .await
    .unwrap();
    let default_names: BTreeSet<String> = default_service
        .native_plugin_loader()
        .unwrap()
        .entries()
        .into_iter()
        .map(|entry| entry.plugin_name.to_string())
        .collect();
    // Both fields are `Arc`s behind an `Arc`, so they are cloned rather than moved out.
    let default_tools = default_service
        .tool_runtime()
        .expect("the default assembly mounts the tool runtime");
    let (default_runtime, default_authority) =
        (default_tools.service.clone(), default_tools.authority.clone());
    // The open phase has mounted the default plugins, among them the skill
    // plugin, which registers the two tools the model loads assets with.
    assert_eq!(
        registered_skill_tool_names(&default_runtime, &default_authority),
        ["Skill", "skill_search"]
    );
    default_service
        .serve_until(std::future::ready(()))
        .await
        .unwrap();
    assert!(
        default_names.contains(SkillCatalogService::NAME),
        "the skill catalogue must be part of the default assembly, saw {default_names:?}"
    );

    let data_dir = tempfile::tempdir().unwrap();
    let service = LocalService::open_with_assembly(
        &data_dir.path().canonicalize().unwrap(),
        "127.0.0.1:0".parse().unwrap(),
        "local-test-token",
        &Profile::default(),
        HostAssembly::default()
            .with_replacement(SkillCatalogService::NAME, MountReplacementSkillCatalog),
    )
    .await
    .unwrap();
    let tools = service
        .tool_runtime()
        .expect("the replacement host mounts the tool runtime");
    let (runtime, authority) = (tools.service.clone(), tools.authority.clone());
    let loader = service.native_plugin_loader().unwrap();
    let address = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let serving = tokio::spawn(async move {
        service
            .serve_until(async {
                let _ = stopped.await;
            })
            .await
    });
    wait_until_ready(address).await;

    let entries = loader.entries();
    let names: BTreeSet<String> = entries
        .iter()
        .map(|entry| entry.plugin_name.to_string())
        .collect();
    assert!(
        names.contains(REPLACEMENT_SKILL_CATALOG_NAME),
        "replacement implementation must be mounted, saw {names:?}"
    );
    assert!(
        !names.contains(SkillCatalogService::NAME),
        "default implementation must be absent, saw {names:?}"
    );
    assert!(
        entries.iter().any(|entry| {
            entry.key.as_ref() == SkillCatalogService::NAME
                && entry.plugin_name.as_ref() == REPLACEMENT_SKILL_CATALOG_NAME
        }),
        "replacement must keep the default plugin ID"
    );
    // The slot replaces the skill plugin as a whole: the two tools it registers
    // leave with it, and the replacement decides what to provide instead.
    assert!(
        registered_skill_tool_names(&runtime, &authority).is_empty(),
        "the tools of the default skill plugin must be gone"
    );

    let _ = stop.send(());
    let result = timeout(DEADLINE, serving)
        .await
        .unwrap_or_else(|_| panic!("replacement host did not stop within {DEADLINE:?}"))
        .unwrap_or_else(|error| panic!("replacement serve task panicked: {error}"));
    assert!(
        result.is_ok(),
        "replacement host must shut down cleanly: {result:?}"
    );
}

#[tokio::test]
async fn replacement_keeps_service_resolvable_for_default_consumers() {
    let data_dir = tempfile::tempdir().unwrap();
    let mounts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let service = LocalService::open_with_assembly(
        &data_dir.path().canonicalize().unwrap(),
        "127.0.0.1:0".parse().unwrap(),
        "local-test-token",
        &Profile::default(),
        HostAssembly::default()
            .with_replacement(
                FeatureFlagSdk::NAME,
                MountReplacementFeatureFlags(mounts.clone()),
            ),
    )
    .await
    .unwrap();

    assert_eq!(mounts.load(std::sync::atomic::Ordering::Relaxed), 1);

    // 受信任调用方经运行内核解析到替代实现，而不是组合根缓存的旧代次。
    let flags = service
        .feature_flags()
        .expect("replacement feature flags must be resolvable");
    assert!(flags.get_feature_value::<bool>(REPLACEMENT_FLAG, false));

    let loader = service.native_plugin_loader().unwrap();
    let address = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let serving = tokio::spawn(async move {
        service
            .serve_until(async {
                let _ = stopped.await;
            })
            .await
    });
    wait_until_ready(address).await;

    let deadline = tokio::time::Instant::now() + DEADLINE;
    loop {
        let active = loader.entries().iter().any(|entry| {
            entry.key.as_ref() == "codeagent.tools.task-list"
                && entry
                    .fiber
                    .as_ref()
                    .is_some_and(|fiber| fiber.state == FiberState::Active)
        });
        if active {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "default task-list consumer did not become active within {DEADLINE:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let entries = loader.entries();
    let replacement = entries
        .iter()
        .find(|entry| entry.key.as_ref() == FeatureFlagSdk::NAME)
        .expect("replacement feature flags entry");
    assert_eq!(
        replacement.plugin_name.as_ref(),
        REPLACEMENT_FEATURE_FLAGS_NAME
    );
    assert!(
        !entries
            .iter()
            .any(|entry| entry.plugin_name.as_ref() == FeatureFlagSdk::NAME)
    );

    // task-list 是 serve 阶段挂载的默认消费者；它必须用替代实现正常激活。
    let task_list = entries
        .iter()
        .find(|entry| entry.key.as_ref() == "codeagent.tools.task-list")
        .expect("default task-list consumer");
    assert_eq!(
        task_list.fiber.as_ref().map(|fiber| fiber.state),
        Some(FiberState::Active)
    );

    let _ = stop.send(());
    let result = timeout(DEADLINE, serving)
        .await
        .unwrap_or_else(|_| panic!("service replacement host did not stop within {DEADLINE:?}"))
        .unwrap_or_else(|error| panic!("service replacement serve task panicked: {error}"));
    assert!(
        result.is_ok(),
        "service replacement host must shut down cleanly: {result:?}"
    );
}

#[tokio::test]
async fn replacing_an_unknown_default_plugin_fails_startup() {
    let data_dir = tempfile::tempdir().unwrap();
    let missing = "test.host-assembly.missing-default";
    let error = LocalService::open_with_assembly(
        &data_dir.path().canonicalize().unwrap(),
        "127.0.0.1:0".parse().unwrap(),
        "local-test-token",
        &Profile::default(),
        HostAssembly::default().with_replacement(missing, NoopMount),
    )
    .await
    .err()
    .expect("replacing an unknown plugin must abort startup");

    let message = error.to_string();
    assert!(
        message.contains(missing),
        "error must name the missing plugin ID: {message}"
    );
}

#[tokio::test]
async fn replacing_the_same_default_plugin_twice_fails_startup() {
    let data_dir = tempfile::tempdir().unwrap();
    let error = LocalService::open_with_assembly(
        &data_dir.path().canonicalize().unwrap(),
        "127.0.0.1:0".parse().unwrap(),
        "local-test-token",
        &Profile::default(),
        HostAssembly::default()
            .with_replacement(SkillCatalogService::NAME, NoopMount)
            .with_replacement(SkillCatalogService::NAME, NoopMount),
    )
    .await
    .err()
    .expect("replacing the same plugin twice must abort startup");

    let message = error.to_string();
    assert!(
        message.contains(SkillCatalogService::NAME),
        "error must name the duplicated plugin ID: {message}"
    );
}

#[tokio::test]
async fn replacement_of_serve_phase_default_is_deferred_until_serving() {
    let data_dir = tempfile::tempdir().unwrap();
    let service = LocalService::open_with_assembly(
        &data_dir.path().canonicalize().unwrap(),
        "127.0.0.1:0".parse().unwrap(),
        "local-test-token",
        &Profile::default(),
        HostAssembly::default().with_replacement(
            codeagent_plugin_session_controller::PLUGIN_ID,
            MountReplacementSessionController,
        ),
    )
    .await
    .unwrap();
    let loader = service.native_plugin_loader().unwrap();
    let address = service.local_addr().unwrap();

    // open 阶段结束时服务阶段插件尚未挂载，替换声明被保留到服务阶段。
    let open_names: BTreeSet<String> = loader
        .entries()
        .into_iter()
        .map(|entry| entry.plugin_name.to_string())
        .collect();
    assert!(
        !open_names.contains(codeagent_plugin_session_controller::PLUGIN_ID),
        "session_controller must only be mounted in the serve phase, saw {open_names:?}"
    );

    let (stop, stopped) = oneshot::channel();
    let serving = tokio::spawn(async move {
        service
            .serve_until(async {
                let _ = stopped.await;
            })
            .await
    });
    wait_until_ready(address).await;

    let entries = loader.entries();
    let names: BTreeSet<String> = entries
        .iter()
        .map(|entry| entry.plugin_name.to_string())
        .collect();
    assert!(
        names.contains(REPLACEMENT_SESSION_CONTROLLER_NAME),
        "replacement implementation must be mounted, saw {names:?}"
    );
    assert!(
        !names.contains(codeagent_plugin_session_controller::PLUGIN_ID),
        "default implementation must be absent, saw {names:?}"
    );
    assert!(
        entries.iter().any(|entry| {
            entry.key.as_ref() == codeagent_plugin_session_controller::PLUGIN_ID
                && entry.plugin_name.as_ref() == REPLACEMENT_SESSION_CONTROLLER_NAME
        }),
        "replacement must keep the default plugin ID"
    );

    let _ = stop.send(());
    let result = timeout(DEADLINE, serving)
        .await
        .unwrap_or_else(|_| panic!("replacement host did not stop within {DEADLINE:?}"))
        .unwrap_or_else(|error| panic!("replacement serve task panicked: {error}"));
    assert!(
        result.is_ok(),
        "replacement host must shut down cleanly: {result:?}"
    );
}

struct CountMount<M>(M, Arc<AtomicUsize>);

impl<M: HostMount + 'static> HostMount for CountMount<M> {
    fn mount<'a>(
        self: Box<Self>,
        context: &'a mut AssemblyContext<'_>,
    ) -> Pin<Box<dyn Future<Output = io::Result<()>> + Send + 'a>> {
        self.1.fetch_add(1, Ordering::Relaxed);
        Box::new(self.0).mount(context)
    }
}

struct ObserveMounts(Arc<Mutex<Vec<String>>>);

impl HostMount for ObserveMounts {
    fn mount<'a>(
        self: Box<Self>,
        context: &'a mut AssemblyContext<'_>,
    ) -> Pin<Box<dyn Future<Output = io::Result<()>> + Send + 'a>> {
        Box::pin(async move {
            let name = "test.host-assembly.observe-mounts";
            let observer = cordis_rs::sdk::FunctionPlugin::new(
                name,
                |ctx: PluginRunContext, seen: Arc<Arc<Mutex<Vec<String>>>>| async move {
                    ctx.on::<InternalStatus>(
                        Listener::observer_sync(move |_, event: StatusChange| {
                            if event.current.state == FiberState::Active {
                                seen.lock()
                                    .unwrap()
                                    .push(event.current.plugin_name.to_string());
                            }
                            Ok(())
                        })
                        .options(ListenerOptions::global()),
                    )
                    .map_err(io::Error::other)?;
                    Ok::<(), io::Error>(())
                },
            );
            context
                .mount(name.into(), observer, self.0)
                .await?
                .ready()
                .await
                .map_err(io::Error::other)?;
            Ok(())
        })
    }
}

#[tokio::test]
async fn replacements_cover_open_and_serve_phase_defaults() {
    let data_dir = tempfile::tempdir().unwrap();
    let mounts = Arc::new(Mutex::new(Vec::new()));
    let skill_calls = Arc::new(AtomicUsize::new(0));
    let session_calls = Arc::new(AtomicUsize::new(0));
    let service = LocalService::open_with_assembly(
        &data_dir.path().canonicalize().unwrap(),
        "127.0.0.1:0".parse().unwrap(),
        "local-test-token",
        &Profile::default(),
        HostAssembly::default()
            .with_pre_assembly(ObserveMounts(mounts.clone()))
            .with_replacement(
                SkillCatalogService::NAME,
                CountMount(MountReplacementSkillCatalog, skill_calls.clone()),
            )
            .with_replacement(
                codeagent_plugin_session_controller::PLUGIN_ID,
                CountMount(MountReplacementSessionController, session_calls.clone()),
            ),
    )
    .await
    .unwrap();
    let loader = service.native_plugin_loader().unwrap();
    let address = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let serving = tokio::spawn(async move {
        service
            .serve_until(async {
                let _ = stopped.await;
            })
            .await
    });
    wait_until_ready(address).await;
    assert_eq!(skill_calls.load(Ordering::Relaxed), 1);
    assert_eq!(session_calls.load(Ordering::Relaxed), 1);

    let entries = loader.entries();
    let names: BTreeSet<String> = entries
        .iter()
        .map(|entry| entry.plugin_name.to_string())
        .collect();
    assert!(
        names.contains(REPLACEMENT_SKILL_CATALOG_NAME),
        "open-phase replacement must be mounted, saw {names:?}"
    );
    assert!(
        names.contains(REPLACEMENT_SESSION_CONTROLLER_NAME),
        "serve-phase replacement must be mounted, saw {names:?}"
    );
    assert!(
        !names.contains(SkillCatalogService::NAME),
        "open-phase default must be unmounted, saw {names:?}"
    );
    assert!(
        !names.contains(codeagent_plugin_session_controller::PLUGIN_ID),
        "serve-phase default must be unmounted, saw {names:?}"
    );

    {
        let mounts = mounts.lock().unwrap();
        for (default, replacement) in [
            (SkillCatalogService::NAME, REPLACEMENT_SKILL_CATALOG_NAME),
            (
                codeagent_plugin_session_controller::PLUGIN_ID,
                REPLACEMENT_SESSION_CONTROLLER_NAME,
            ),
        ] {
            assert_eq!(
                mounts
                    .iter()
                    .filter(|name| name.as_str() == default)
                    .count(),
                0
            );
            assert_eq!(
                mounts
                    .iter()
                    .filter(|name| name.as_str() == replacement)
                    .count(),
                1
            );
        }
    }

    let _ = stop.send(());
    let result = timeout(DEADLINE, serving)
        .await
        .unwrap_or_else(|_| panic!("mixed replacement host did not stop within {DEADLINE:?}"))
        .unwrap_or_else(|error| panic!("mixed replacement serve task panicked: {error}"));
    assert!(
        result.is_ok(),
        "mixed replacement host must shut down cleanly: {result:?}"
    );
}

#[tokio::test]
async fn replacement_absent_in_both_phases_fails_before_serving() {
    let data_dir = tempfile::tempdir().unwrap();
    let missing = "codeagent.event-http";
    let mut profile = Profile::default();
    // 关闭 SSE 后该服务阶段默认插件不会挂载；它仍在默认计划内，因此 open 阶段
    // 只把替换留到服务阶段，由第二趟报告未匹配。
    profile.transport.sse = false;
    let service = LocalService::open_with_assembly(
        &data_dir.path().canonicalize().unwrap(),
        "127.0.0.1:0".parse().unwrap(),
        "local-test-token",
        &profile,
        HostAssembly::default().with_replacement(missing, NoopMount),
    )
    .await
    .unwrap();
    let address = service.local_addr().unwrap();

    // 未匹配的替换声明不会阻塞 open；两趟结束后仍找不到默认插件才在服务前失败。
    let error = timeout(DEADLINE, service.serve_until(std::future::pending()))
        .await
        .unwrap_or_else(|_| panic!("unmatched replacement did not fail within {DEADLINE:?}"))
        .err()
        .expect("an unmatched replacement must abort startup before serving");
    assert!(
        error.to_string().contains(missing),
        "error must name the missing plugin ID: {error}"
    );
    assert!(
        !matches!(
            timeout(Duration::from_secs(2), health_ready(address)).await,
            Ok(Ok(true))
        ),
        "failed replacement host must not report ready"
    );
}

#[tokio::test]
async fn assemble_runs_custom_host_and_releases_resources_on_repeated_shutdown() {
    use core_bootstrap::{AssemblyRequest, ShutdownReason, assemble};

    let data_dir = tempfile::tempdir().unwrap();
    let path = data_dir.path().canonicalize().unwrap();
    let order = Arc::new(Mutex::new(Vec::new()));
    let core = timeout(
        DEADLINE,
        assemble(
            AssemblyRequest::new(&path, "127.0.0.1:0".parse().unwrap(), "local-test-token")
                .with_profile(Profile::default())
                .with_assembly(HostAssembly::default().with_post_assembly(ObserveToolRuntime {
                    order: order.clone(),
                    label: "custom-host",
                    expected: true,
                })),
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(*order.lock().unwrap(), ["custom-host"]);
    let address = core.local_addr().unwrap();
    timeout(DEADLINE, async {
        let (first, second, terminal) = tokio::join!(
            core.shutdown(ShutdownReason::Requested),
            core.shutdown(ShutdownReason::Maintenance),
            core.wait(),
        );
        first.unwrap();
        second.unwrap();
        terminal.unwrap();
    })
    .await
    .unwrap();
    let restarted = timeout(
        DEADLINE,
        assemble(AssemblyRequest::new(&path, address, "local-test-token")),
    )
    .await
    .unwrap()
    .unwrap();
    timeout(DEADLINE, restarted.shutdown(ShutdownReason::Requested))
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn assemble_reports_bad_replacement_without_invoking_host_hooks() {
    use core_bootstrap::{AssembleError, AssemblyPlanError, AssemblyRequest, assemble};

    let data_dir = tempfile::tempdir().unwrap();
    let order = Arc::new(Mutex::new(Vec::new()));
    let result = assemble(
        AssemblyRequest::new(
            data_dir.path().canonicalize().unwrap(),
            "127.0.0.1:0".parse().unwrap(),
            "local-test-token",
        )
        .with_assembly(
            HostAssembly::default()
                .with_pre_assembly(ObserveToolRuntime {
                    order: order.clone(),
                    label: "should-not-run",
                    expected: false,
                })
                .with_replacement("test.host-assembly.unknown", NoopMount),
        ),
    )
    .await;
    assert!(matches!(
        result,
        Err(AssembleError::Plan(AssemblyPlanError::UnknownReplacement(id)))
            if id.as_str() == "test.host-assembly.unknown"
    ));
    assert!(order.lock().unwrap().is_empty());
}

#[tokio::test]
async fn invalid_host_plans_do_not_enter_any_mount_hook() {
    use core_bootstrap::{AssembleError, AssemblyPlanError, AssemblyRequest, assemble};

    let path = tempfile::tempdir().unwrap();
    let path = path.path().canonicalize().unwrap();
    let slot = SkillCatalogService::NAME;
    let plans = [
        (
            HostAssembly::default().with_mount(
                PlanEntry::new("test.missing", Batch::Domain).requires("test.unpublished"),
                NoopMount,
            ),
            "test.unpublished",
        ),
        (
            HostAssembly::default()
                .with_mount(
                    PlanEntry::new("test.cycle-left", Batch::Domain)
                        .provides("test.left")
                        .requires("test.right"),
                    NoopMount,
                )
                .with_mount(
                    PlanEntry::new("test.cycle-right", Batch::Domain)
                        .provides("test.right")
                        .requires("test.left"),
                    NoopMount,
                ),
            "test.cycle-left",
        ),
        (
            HostAssembly::default()
                .with_mount(PlanEntry::new("test.duplicate", Batch::Domain), NoopMount)
                .with_mount(PlanEntry::new("test.duplicate", Batch::Domain), NoopMount),
            "test.duplicate",
        ),
        (
            HostAssembly::default()
                .with_replacement(slot, NoopMount)
                .with_mount(PlanEntry::new(slot, Batch::Domain), NoopMount),
            slot,
        ),
    ];
    for (plan, diagnostic) in plans {
        let order = Arc::new(Mutex::new(Vec::new()));
        let result = assemble(
            AssemblyRequest::new(path.clone(), "127.0.0.1:0".parse().unwrap(), "local-test-token")
                .with_assembly(plan.with_pre_assembly(ObserveToolRuntime {
                    order: order.clone(),
                    label: "unexpected mount",
                    expected: false,
                })),
        )
        .await;
        let Err(AssembleError::Plan(AssemblyPlanError::Invalid(error))) = result else {
            panic!("expected a rejected plan for {diagnostic}");
        };
        assert!(error.to_string().contains(diagnostic), "{error}");
        assert!(order.lock().unwrap().is_empty());
    }
}

struct PausedHostMount {
    entered: oneshot::Sender<()>,
    resume: oneshot::Receiver<()>,
}

impl HostMount for PausedHostMount {
    fn mount<'a>(
        self: Box<Self>,
        _context: &'a mut AssemblyContext<'_>,
    ) -> Pin<Box<dyn Future<Output = io::Result<()>> + Send + 'a>> {
        Box::pin(async move {
            let _ = self.entered.send(());
            self.resume.await.map_err(io::Error::other)
        })
    }
}

#[tokio::test]
async fn assemble_waits_for_the_last_custom_mount() {
    use core_bootstrap::{AssemblyRequest, ShutdownReason, assemble};

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().canonicalize().unwrap();
    let (entered, mount_started) = oneshot::channel();
    let (resume, mount_released) = oneshot::channel();
    let request = AssemblyRequest::new(path, "127.0.0.1:0".parse().unwrap(), "fixture")
        .with_assembly(HostAssembly::default().with_post_assembly(PausedHostMount {
            entered,
            resume: mount_released,
        }));
    let mut startup = Box::pin(assemble(request));
    timeout(DEADLINE, async {
        tokio::select! {
            result = &mut startup => panic!("assembly completed ahead of the last host hook: {}", result.is_ok()),
            result = mount_started => result.unwrap(),
        }
    })
    .await
    .unwrap();
    let pending = std::future::poll_fn(|cx| {
        std::task::Poll::Ready(startup.as_mut().poll(cx).is_pending())
    })
    .await;
    assert!(pending, "the last host hook still owns the readiness barrier");
    resume.send(()).unwrap();
    let core = timeout(DEADLINE, startup).await.unwrap().unwrap();
    assert!(timeout(DEADLINE, health_ready(core.local_addr().unwrap()))
        .await
        .unwrap()
        .unwrap());
    timeout(DEADLINE, core.shutdown(ShutdownReason::Requested))
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn cancelling_assemble_while_a_host_hook_is_pending_releases_startup_resources() {
    use core_bootstrap::{AssemblyRequest, ShutdownReason, assemble};

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().canonicalize().unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let (entered, mount_started) = oneshot::channel();
    let (resume, mount_released) = oneshot::channel();
    let request = AssemblyRequest::new(&path, address, "local-test-token")
        .with_assembly(HostAssembly::default().with_post_assembly(PausedHostMount {
            entered,
            resume: mount_released,
        }));
    let task = tokio::spawn(assemble(request));
    mount_started.await.unwrap();
    task.abort();
    match task.await {
        Err(error) => assert!(error.is_cancelled()),
        Ok(_) => panic!("aborted assembly must not complete"),
    }
    drop(resume);

    // 取消后监听端口由插件代次异步释放；同一地址与数据目录随后可以重启。
    timeout(Duration::from_secs(5), async {
        loop {
            if std::net::TcpListener::bind(address).is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("cancelled assembly must release the listener");
    let restarted = timeout(
        DEADLINE,
        assemble(AssemblyRequest::new(&path, address, "local-test-token")),
    )
    .await
    .unwrap()
    .unwrap();
    timeout(DEADLINE, restarted.shutdown(ShutdownReason::Requested))
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn missing_replacement_flag_service_releases_startup_resources() {
    use core_bootstrap::{AssembleError, AssemblyRequest, ShutdownReason, assemble};

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().canonicalize().unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);

    let request = AssemblyRequest::new(&path, address, "local-test-token")
        .with_assembly(HostAssembly::default().with_replacement(FeatureFlagSdk::NAME, NoopMount));
    let error = timeout(DEADLINE, assemble(request)).await.unwrap();
    assert!(matches!(error, Err(AssembleError::Open(_))));
    assert!(std::net::TcpListener::bind(address).is_ok());

    let restarted = timeout(
        DEADLINE,
        assemble(AssemblyRequest::new(&path, address, "local-test-token")),
    )
    .await
    .unwrap()
    .unwrap();
    timeout(DEADLINE, restarted.shutdown(ShutdownReason::Requested))
        .await
        .unwrap()
        .unwrap();
}

struct MountReplacementSlot(&'static str);

impl HostMount for MountReplacementSlot {
    fn mount<'a>(
        self: Box<Self>,
        context: &'a mut AssemblyContext<'_>,
    ) -> Pin<Box<dyn Future<Output = io::Result<()>> + Send + 'a>> {
        Box::pin(async move {
            let plugin = cordis_rs::sdk::FunctionPlugin::new(
                "test.host-assembly.replacement-slot",
                |_: PluginRunContext, _: Arc<()>| async { Ok::<(), io::Error>(()) },
            );
            context.mount(self.0.into(), plugin, ())
                .await?.ready().await.map_err(io::Error::other)?;
            Ok(())
        })
    }
}

#[tokio::test]
async fn sandbox_orchestration_replacement_skips_the_default_mount() {
    let slot = "codeagent.sandbox.orchestration";
    assert_serving_slot_replacement(slot, slot).await;
}

#[tokio::test]
async fn task_list_replacement_is_selected_before_the_default_mount() {
    assert_serving_slot_replacement("codeagent.tools.task-list", "codeagent.tools.task-list").await;
}

#[tokio::test]
async fn event_http_replacement_is_selected_before_the_default_mount() {
    assert_serving_slot_replacement("codeagent.event-http", "codeagent.event-http").await;
}

#[tokio::test]
async fn prompt_history_replacement_skips_the_default_mount() {
    assert_serving_slot_replacement("session-prompt-history", "codeagent.session-prompt-history").await;
}

#[tokio::test]
async fn session_revert_replacement_skips_the_default_mount() {
    use context_management_contracts::session::service::SessionRevertService;
    let slot = SessionRevertService::NAME;
    assert_serving_slot_replacement(slot, slot).await;
}

async fn assert_serving_slot_replacement(slot: &'static str, default_name: &str) {
    use core_bootstrap::{AssemblyRequest, ShutdownReason, assemble};

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().canonicalize().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = Arc::new(Mutex::new(Vec::new()));
    let request = AssemblyRequest::new(path, "127.0.0.1:0".parse().unwrap(), "fixture")
        .with_assembly(
            HostAssembly::default()
                .with_pre_assembly(ObserveMounts(observed.clone()))
                .with_replacement(slot, CountMount(MountReplacementSlot(slot), calls.clone())),
        );
    let core = timeout(DEADLINE, assemble(request)).await.unwrap().unwrap();
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    {
        let observed = observed.lock().unwrap();
        assert!(!observed.iter().any(|name| name == default_name));
        assert_eq!(observed.iter().filter(|name| *name == "test.host-assembly.replacement-slot").count(), 1);
    }
    timeout(DEADLINE, core.shutdown(ShutdownReason::Requested))
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn event_http_replacement_must_activate_before_readiness() {
    use core_bootstrap::{AssembleError, AssemblyRequest, assemble};

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().canonicalize().unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);

    let request = AssemblyRequest::new(path, address, "fixture").with_assembly(
        HostAssembly::default().with_replacement("codeagent.event-http", NoopMount),
    );
    let result = timeout(DEADLINE, assemble(request)).await.unwrap();
    let Err(AssembleError::Readiness(error)) = result else {
        panic!("an unmounted event replacement must fail before readiness");
    };
    assert!(error.to_string().contains("codeagent.event-http"));
    assert!(std::net::TcpListener::bind(address).is_ok());
}

#[tokio::test]
async fn session_statusline_replacement_must_activate_before_readiness() {
    use core_bootstrap::{AssembleError, AssemblyRequest, assemble};

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().canonicalize().unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);

    let request = AssemblyRequest::new(path, address, "fixture").with_assembly(
        HostAssembly::default().with_replacement("session-statusline", NoopMount),
    );
    let result = timeout(DEADLINE, assemble(request)).await.unwrap();
    let Err(AssembleError::Readiness(error)) = result else {
        panic!("an unmounted event replacement must fail before readiness");
    };
    assert!(error.to_string().contains("session-statusline"));
    assert!(std::net::TcpListener::bind(address).is_ok());
}

#[tokio::test]
async fn session_statusline_replacement_skips_the_default_mount() {
    use core_bootstrap::{AssemblyRequest, ShutdownReason, assemble};

    const SLOT: &str = "session-statusline";
    const DEFAULT: &str = "codeagent.session-statusline";
    const REPLACEMENT: &str = "test.host-assembly.replacement-slot";
    for replace in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().canonicalize().unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let observed = Arc::new(Mutex::new(Vec::new()));
        let mut host = HostAssembly::default().with_pre_assembly(ObserveMounts(observed.clone()));
        if replace {
            host = host.with_replacement(SLOT, CountMount(MountReplacementSlot(SLOT), calls.clone()));
        }
        let request = AssemblyRequest::new(path, "127.0.0.1:0".parse().unwrap(), "fixture")
            .with_assembly(host);
        let core = timeout(DEADLINE, assemble(request)).await.unwrap().unwrap();
        assert_eq!(calls.load(Ordering::Relaxed), usize::from(replace));
        {
            let observed = observed.lock().unwrap();
            assert_eq!(observed.iter().filter(|name| name.as_str() == DEFAULT).count(), usize::from(!replace));
            assert_eq!(observed.iter().filter(|name| name.as_str() == REPLACEMENT).count(), usize::from(replace));
        }
        timeout(DEADLINE, core.shutdown(ShutdownReason::Requested))
            .await
            .unwrap()
            .unwrap();
    }
}

#[tokio::test]
async fn failed_shutdown_status_publication_preserves_phase_and_releases_resources() {
    use core_bootstrap::{AssemblyRequest, ShutdownError, ShutdownReason, assemble};
    use core_runtime_services::shutdown::LifecyclePhase;

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().canonicalize().unwrap();
    let request = |address| AssemblyRequest::new(&path, address, "local-test-token");
    let core = timeout(DEADLINE, assemble(request("127.0.0.1:0".parse().unwrap())))
        .await
        .unwrap()
        .unwrap();
    let address = core.local_addr().unwrap();
    let status = path.join("service-status.json");
    std::fs::remove_file(&status).unwrap();
    std::fs::create_dir(&status).unwrap();

    let failure = Err(ShutdownError::Failed(LifecyclePhase::ReleaseInstance));
    assert_eq!(
        timeout(DEADLINE, core.shutdown(ShutdownReason::Maintenance))
            .await
            .unwrap(),
        failure
    );
    assert_eq!(timeout(DEADLINE, core.wait()).await.unwrap(), failure);
    std::fs::remove_dir(&status).unwrap();
    let reopened = timeout(DEADLINE, assemble(request(address)))
        .await
        .unwrap()
        .unwrap();
    timeout(DEADLINE, reopened.shutdown(ShutdownReason::Requested))
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn product_can_assemble_settings_model_routes() {
    use core_bootstrap::{AssemblyRequest, ShutdownReason, assemble};

    let directory = tempfile::tempdir().unwrap();
    let mut request = AssemblyRequest::new(
        directory.path().canonicalize().unwrap(),
        "127.0.0.1:0".parse().unwrap(),
        "fixture",
    )
    .with_settings_models();
    let routes = request.observe_route_inventory();
    let core = timeout(DEADLINE, assemble(request)).await.unwrap().unwrap();
    let routes = timeout(DEADLINE, routes).await.unwrap().unwrap().unwrap();
    assert!(routes.iter().any(|route| route.path.as_ref() == "/api/v1/model-providers/{provider_id}"));
    timeout(DEADLINE, core.shutdown(ShutdownReason::Requested))
        .await
        .unwrap()
        .unwrap();
}
