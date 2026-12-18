//! 默认装配声明与真实启动顺序的交叉验证。
//!
//! 声明文件通过 `#[path]` 直接编入测试 crate：测试 crate 不直接依赖
//! `core-bootstrap-plan`，这样测试与生产代码共享同一份声明源码。
//! 声明源码随 S30 迁入 `core-bootstrap-plan`，组合层不再持有该文件。

#[path = "../../../bootstrap-plan/src/default_plan.rs"]
mod default_plan;

use codeagent_plugin_configuration_and_feature_flags::Profile;
use cordis_rs::{
    FiberState, InternalStatus, Listener, ListenerOptions, Plugin, PluginRunContext, StatusChange,
};
use core_bootstrap::{AssemblyContext, HostAssembly, HostMount, LocalService};
use core_contracts::PluginId;
use std::{
    collections::{HashMap, HashSet},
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

const OBSERVER_ID: &str = "test.default-plan-transitions";
const DEADLINE: Duration = Duration::from_secs(120);

/// 一次已提交的 fiber 状态变化；这里只关心插件名与是否首次 Active。
#[derive(Clone, Debug)]
struct Transition {
    plugin: Arc<str>,
    state: FiberState,
}

impl From<StatusChange> for Transition {
    fn from(change: StatusChange) -> Self {
        Self {
            plugin: change.current.plugin_name.clone(),
            state: change.current.state,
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
            .options(ListenerOptions::global()),
        )
        .map_err(io::Error::other)?;
        Ok(())
    }
}

/// 通过宿主 pre 装配钩子，在默认运行插件之前把观测器挂进同一个运行时。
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

fn declared_ids(plan: &core_assembly::AssemblyPlan) -> Vec<String> {
    plan.entries()
        .iter()
        .map(|entry| entry.plugin_id.to_string())
        .collect()
}

#[test]
fn declared_plan_validates() {
    default_plan::plan()
        .validate()
        .expect("the default plan must have unique IDs and closed dependencies");
}

/// 声明顺序本身必须满足已声明的依赖：每个 `requires` 的提供方都排在消费方之前。
///
/// `AssemblyPlan::order()` 按“就绪层级”分组，同一层级内保持输入顺序；它不承诺
/// 保留跨层级的输入顺序。当前命令式挂载顺序在不同层级之间交错（例如先挂载
/// 依赖 Workspace 的会话元数据消费者，再挂载没有服务依赖的计量服务），因此
/// `order()` 的完整序列会与声明顺序不同：声明第 10 项是 `codeagent.mcp`
/// （依赖工具运行时，层级 1），而 `order()` 会先输出所有层级 0 的条目（如
/// `codeagent.web.runtime`）。这里分别断言：
///
/// 1. 声明顺序是合法拓扑序；
/// 2. `order()` 是同一组条目的合法拓扑序。
#[test]
fn declaration_order_satisfies_declared_dependencies() {
    let plan = default_plan::plan();
    let entries = plan.entries();
    let declared = declared_ids(&plan);

    for (consumer, entry) in entries.iter().enumerate() {
        for service in &entry.requires {
            let providers: Vec<usize> = entries
                .iter()
                .enumerate()
                .filter(|(_, candidate)| candidate.provides.iter().any(|p| p == service))
                .map(|(position, _)| position)
                .collect();
            assert!(
                !providers.is_empty(),
                "{} requires {service}, which no declaration provides",
                entry.plugin_id
            );
            assert!(
                providers.iter().all(|provider| *provider < consumer),
                "{} requires {service}, but a provider is declared after it",
                entry.plugin_id
            );
        }
    }

    let ordered = plan
        .order()
        .expect("a valid declaration must also be orderable");
    assert_eq!(ordered.len(), declared.len());
    let ordered_set: HashSet<&str> = ordered.iter().map(|id| id.as_str()).collect();
    let declared_set: HashSet<&str> = declared.iter().map(String::as_str).collect();
    assert_eq!(ordered_set, declared_set, "order() must be a permutation");

    let ordered_index: HashMap<&str, usize> = ordered
        .iter()
        .enumerate()
        .map(|(position, id)| (id.as_str(), position))
        .collect();
    for entry in entries {
        let consumer = ordered_index[entry.plugin_id.as_str()];
        for service in &entry.requires {
            for candidate in entries {
                if candidate
                    .provides
                    .iter()
                    .any(|provided| provided == service)
                {
                    let provider = ordered_index[candidate.plugin_id.as_str()];
                    assert!(
                        provider < consumer,
                        "order() placed a provider of {service} after {}",
                        entry.plugin_id
                    );
                }
            }
        }
    }
}

/// 用真实启动观察到的首次 Active 顺序交叉验证声明顺序。
///
/// 观测器经公开的 pre 装配钩子挂载，早于默认运行插件；核心服务（HTTP、配置）
/// 在它之前挂载，因此不会出现在记录里。断言只覆盖“声明中出现且被观测到”的
/// 插件，并要求它们的相对顺序与声明一致。
#[tokio::test]
async fn observed_first_active_order_matches_declaration() {
    let directory = tempfile::tempdir().unwrap();
    let transitions = Arc::new(Mutex::new(Vec::new()));
    let service = LocalService::open_with_assembly(
        &directory.path().canonicalize().unwrap(),
        "127.0.0.1:0".parse().unwrap(),
        "local-default-plan-test",
        &Profile::default(),
        HostAssembly::default().with_pre_assembly(MountObserver(Arc::clone(&transitions))),
    )
    .await
    .unwrap();
    let address = service.local_addr().unwrap();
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
    let _ = stop.send(());
    timeout(DEADLINE, serving)
        .await
        .expect("server must stop after the test")
        .unwrap()
        .unwrap();

    let mut first_active: HashMap<String, usize> = HashMap::new();
    for (position, transition) in startup.iter().enumerate() {
        if transition.state == FiberState::Active && transition.plugin.as_ref() != OBSERVER_ID {
            first_active
                .entry(transition.plugin.to_string())
                .or_insert(position);
        }
    }

    let plan = default_plan::plan();
    let declared = declared_ids(&plan);
    let lsp = "codeagent.tool.lsp";
    assert_eq!(
        declared.iter().any(|id| id == lsp),
        cfg!(feature = "default-tool-lsp"),
        "the default plan must reflect the LSP feature"
    );
    assert_eq!(
        first_active.contains_key(lsp),
        cfg!(feature = "default-tool-lsp"),
        "the observed LSP mount must reflect the LSP feature"
    );
    let observed_declared: Vec<&String> = declared
        .iter()
        .filter(|id| first_active.contains_key(*id))
        .collect();
    assert!(
        observed_declared.len() >= 20,
        "the observer must see a meaningful part of the declared default assembly, saw \
         {observed_declared:?}"
    );

    for pair in observed_declared.windows(2) {
        let (earlier, later) = (&pair[0], &pair[1]);
        let earlier_position = first_active[earlier.as_str()];
        let later_position = first_active[later.as_str()];
        assert!(
            earlier_position < later_position,
            "declared order says {earlier} precedes {later}, but first Active order was \
             {earlier_position} then {later_position}"
        );
    }
}
