//! 生产插件集合启动时，没有插件因为依赖服务晚发布而被运行内核重启。
//!
//! 设计依据：`bootstrap.md` §9.2 与 `CodeAgent-code-view.md` §8.1 的两条挂载顺序规则。
//! 必需依赖未就绪的插件保持等待，提供方就绪后首次启动；已经启动的消费方如果等到
//! 提供方晚发布，运行内核会退役当前代次并重新 apply，这正是本测试要排除的重启。

use codeagent_plugin_configuration_and_feature_flags::Profile;
use cordis_rs::{
    FiberId, FiberState, GenerationId, InternalStatus, Listener, ListenerOptions, Plugin,
    PluginRunContext, StatusChange,
};
use core_bootstrap::{AssemblyContext, HostAssembly, HostMount, LocalService};
use core_contracts::PluginId;
use std::{
    collections::{HashMap, HashSet, hash_map::Entry},
    convert::Infallible,
    future::Future,
    io,
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};

const OBSERVER_ID: &str = "test.startup-transitions";
/// `serve_inner` 开头由 `mount_permissions` 挂载的生产插件；它出现在记录里说明观测器
/// 在 `open` 返回之后仍然存活，覆盖了服务阶段挂载的全部插件。
const SERVING_PHASE_PLUGIN: &str = "codeagent.permission";
const DEADLINE: Duration = Duration::from_secs(120);

/// 一次已提交的 fiber 状态变化。`generation` 是本次 apply 的代次，重启会换新代次。
#[derive(Clone, Debug, PartialEq, Eq)]
struct Transition {
    plugin: Arc<str>,
    fiber: FiberId,
    previous: FiberState,
    state: FiberState,
    generation: Option<GenerationId>,
    revision: u64,
}

impl From<StatusChange> for Transition {
    fn from(change: StatusChange) -> Self {
        Self {
            plugin: change.current.plugin_name.clone(),
            fiber: change.current.fiber_id,
            previous: change.previous,
            state: change.current.state,
            generation: change.current.generation_id,
            revision: change.current.revision,
        }
    }
}

/// 只订阅 `internal/status` 的观测插件，记录运行内核提交的每一次状态变化。
struct TransitionObserver;

impl Plugin for TransitionObserver {
    type Config = Arc<Mutex<Vec<Transition>>>;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        OBSERVER_ID
    }

    fn prepare(&self, seen: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(seen)
    }

    async fn apply(&self, ctx: PluginRunContext, seen: &Self::Input) -> io::Result<()> {
        let seen = Arc::clone(seen);
        ctx.on::<InternalStatus>(
            Listener::observer_sync(move |_, change: StatusChange| {
                seen.lock().unwrap().push(Transition::from(change));
                Ok(())
            })
            // 事件按 scope 路由；观测器要看到所有生产插件的 fiber，而不是只看自己的 scope。
            .options(ListenerOptions::global()),
        )
        .map_err(io::Error::other)?;
        Ok(())
    }
}

/// 通过宿主 pre 装配钩子，在默认运行插件之前把观测器挂进同一个生产运行时。
struct MountObserver(Arc<Mutex<Vec<Transition>>>);

impl HostMount for MountObserver {
    fn mount<'a>(
        self: Box<Self>,
        context: &'a mut AssemblyContext<'_>,
    ) -> Pin<Box<dyn Future<Output = io::Result<()>> + Send + 'a>> {
        Box::pin(async move {
            let handle = context
                .mount(PluginId::from(OBSERVER_ID), TransitionObserver, self.0)
                .await?;
            handle.ready().await.map_err(io::Error::other)?;
            Ok(())
        })
    }
}

/// HTTP 开始应答即表示 `serve_inner` 已完成全部挂载并进入监听。
async fn wait_until_serving(address: std::net::SocketAddr) {
    let deadline = tokio::time::Instant::now() + DEADLINE;
    loop {
        match timeout(Duration::from_secs(5), health(address)).await {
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

async fn health(address: std::net::SocketAddr) -> io::Result<bool> {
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
    let ready = headers.starts_with("HTTP/1.1 200")
        && serde_json::from_str::<serde_json::Value>(body)
            .ok()
            .and_then(|value| value.get("status")?.as_str().map(str::to_owned))
            .is_some_and(|status| status == "ready");
    Ok(ready)
}

/// SDV for the production plugin set starting without dependency-driven restarts.
/// # Brief
/// Start the default production assembly with a transition observer mounted before the default
/// runtime plugins, wait until the server serves, and assert that no production fiber left
/// `Active` during startup and that every fiber became active in exactly one generation. The
/// loader's final snapshots must still carry the generation observed at first activation.
///
/// 重启在 Cordis 里的可观测形态是：已经 `Active` 的 fiber 先进入 `Unloading`（退役当前代次），
/// 再以新的 `generation_id` 进入 `Loading` 并重新 `Active`；依赖目标变成缺失时中间态也可能是
/// `Pending`。因此这里不依赖单一的状态对，而是要求启动窗口内 fiber 一旦 `Active` 就不再离开，
/// 并且只在一个代次里成为 `Active`。
///
/// 局限：观测器经公开的 pre 装配钩子挂载，Loader、LaunchContext、EventScopes、HTTP 服务、
/// 存储等在它之前挂载的基础设施插件不在事件记录内；这些插件只能通过最终的 Loader 快照
/// 间接检查。`BuiltinRuntimeObserver::snapshot()` 只返回各状态计数，不能区分重启，所以
/// 本测试不使用它作为断言依据。
#[tokio::test]
async fn production_plugins_start_without_dependency_driven_restarts() {
    let directory = tempfile::tempdir().unwrap();
    let transitions = Arc::new(Mutex::new(Vec::new()));
    let service = LocalService::open_with_assembly(
        &directory.path().canonicalize().unwrap(),
        "127.0.0.1:0".parse().unwrap(),
        "local-startup-test",
        &Profile::default(),
        HostAssembly::default().with_pre_assembly(MountObserver(Arc::clone(&transitions))),
    )
    .await
    .unwrap();
    let address = service.local_addr().unwrap();
    let loader = service.native_plugin_loader().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let serving = tokio::spawn(async move {
        service
            .serve_until(async {
                let _ = stopped.await;
            })
            .await
    });
    wait_until_serving(address).await;

    // 关停前取样：关停产生的 Active -> Unloading -> Disposed 不属于启动过程。
    let startup = transitions.lock().unwrap().clone();
    let entries = loader.entries();
    let _ = stop.send(());
    timeout(DEADLINE, serving)
        .await
        .expect("server must stop after the test")
        .unwrap()
        .unwrap();

    let production: Vec<Transition> = startup
        .into_iter()
        .filter(|transition| transition.plugin.as_ref() != OBSERVER_ID)
        .collect();
    let active_plugins: HashSet<&str> = production
        .iter()
        .filter(|transition| transition.state == FiberState::Active)
        .map(|transition| transition.plugin.as_ref())
        .collect();
    assert!(
        active_plugins.len() >= 10,
        "observer must see the production plugin set start, saw {active_plugins:?}"
    );
    assert!(
        active_plugins.contains(SERVING_PHASE_PLUGIN),
        "observer must still record plugins mounted while serving"
    );

    let mut trails: HashMap<FiberId, Vec<&Transition>> = HashMap::new();
    for transition in &production {
        trails.entry(transition.fiber).or_default().push(transition);
    }
    let mut restarted: Vec<String> = Vec::new();
    for (fiber, trail) in &trails {
        let left_active = trail
            .iter()
            .any(|transition| transition.previous == FiberState::Active);
        let generations: HashSet<Option<GenerationId>> = trail
            .iter()
            .filter(|transition| transition.state == FiberState::Active)
            .map(|transition| transition.generation)
            .collect();
        if left_active || generations.len() > 1 {
            let states = trail
                .iter()
                .map(|transition| {
                    format!(
                        "{:?}>{:?}(g{:?})",
                        transition.previous, transition.state, transition.generation
                    )
                })
                .collect::<Vec<_>>()
                .join(" ");
            restarted.push(format!("{} (fiber {fiber:?}): {states}", trail[0].plugin));
        }
    }
    restarted.sort();
    assert!(
        restarted.is_empty(),
        "production plugins restarted during startup:\n{}",
        restarted.join("\n")
    );

    // 事件记录与 Loader 最终快照互相印证：最终代次仍是首次 Active 的那一代。
    let mut first_activation: HashMap<FiberId, &Transition> = HashMap::new();
    for transition in production
        .iter()
        .filter(|transition| transition.state == FiberState::Active)
    {
        if let Entry::Vacant(vacant) = first_activation.entry(transition.fiber) {
            vacant.insert(transition);
        }
    }
    for entry in &entries {
        let Some(fiber) = &entry.fiber else {
            continue;
        };
        let Some(first) = first_activation.get(&fiber.fiber_id) else {
            continue;
        };
        assert_eq!(
            fiber.generation_id, first.generation,
            "{} runs a different generation than the one that first became active",
            entry.plugin_name
        );
        assert_eq!(
            fiber.state,
            FiberState::Active,
            "{} is no longer active once startup completed",
            entry.plugin_name
        );
    }
}
