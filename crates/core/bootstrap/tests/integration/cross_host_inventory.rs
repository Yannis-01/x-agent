//! 跨宿主验收的进程内最小形态：默认宿主与追加了定制插件的第二宿主，默认插件集合必须一致。
//!
//! 比较插件 ID 及就绪时的插件路由登记。发布制品与宿主静态路由由独立验收覆盖。

use codeagent_plugin_configuration_and_feature_flags::Profile;
use cordis_rs::{Plugin, PluginRunContext, Service};
use core_bootstrap::{
    AssembleError, AssemblyContext, AssemblyRequest, HostAssembly, HostMount, LocalService,
    RegisteredRoute, ShutdownReason, assemble,
};
use core_contracts::PluginId;
use std::{
    collections::BTreeSet, convert::Infallible, future::Future, io, path::Path, pin::Pin,
    sync::Arc, time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::oneshot,
    task::JoinHandle,
    time::timeout,
};

const MARKER_PLUGIN_ID: &str = "test.cross-host.marker";
const MARKER_SERVICE_NAME: &str = "test.cross-host.marker-service";
/// `serve` 阶段由 `mount_permissions` 挂载的默认插件，用来确认取样覆盖了服务阶段。
const KNOWN_DEFAULT_PLUGIN: &str = "codeagent.permission";
const DEADLINE: Duration = Duration::from_secs(120);

struct MarkerService;

impl Service for MarkerService {
    const NAME: &'static str = MARKER_SERVICE_NAME;
}

struct MarkerPlugin;

impl Plugin for MarkerPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        MARKER_PLUGIN_ID
    }

    fn prepare(&self, _: ()) -> Result<(), Infallible> {
        Ok(())
    }

    async fn apply(&self, ctx: PluginRunContext, _: &()) -> io::Result<()> {
        ctx.provide(Arc::new(MarkerService))
            .map_err(io::Error::other)?;
        Ok(())
    }
}

/// 在默认装配之后追加标记插件，并等待它发布标记服务。
struct MountMarker;

impl HostMount for MountMarker {
    fn mount<'a>(
        self: Box<Self>,
        context: &'a mut AssemblyContext<'_>,
    ) -> Pin<Box<dyn Future<Output = io::Result<()>> + Send + 'a>> {
        Box::pin(async move {
            let handle = context
                .mount(PluginId::from(MARKER_PLUGIN_ID), MarkerPlugin, ())
                .await?;
            handle.ready().await.map_err(io::Error::other)?;
            Ok(())
        })
    }
}

struct RunningHost {
    ids: BTreeSet<String>,
    routes: Vec<(String, String, String)>,
    stop: Option<oneshot::Sender<()>>,
    serving: JoinHandle<io::Result<()>>,
}

async fn start_default(data_dir: &Path) -> RunningHost {
    let service = LocalService::open(
        &data_dir.canonicalize().unwrap(),
        "127.0.0.1:0".parse().unwrap(),
        "cross-host-default-token",
    )
    .await
    .unwrap();
    serve_and_sample(service).await
}

async fn start_with_marker(data_dir: &Path) -> RunningHost {
    let service = LocalService::open_with_assembly(
        &data_dir.canonicalize().unwrap(),
        "127.0.0.1:0".parse().unwrap(),
        "cross-host-marker-token",
        &Profile::default(),
        HostAssembly::default().with_post_assembly(MountMarker),
    )
    .await
    .unwrap();
    serve_and_sample(service).await
}

async fn serve_and_sample(mut service: LocalService) -> RunningHost {
    let inventory = service.observe_route_inventory();
    let address = service.local_addr().unwrap();
    let loader = service.native_plugin_loader().unwrap();
    let (stop, stopped) = oneshot::channel();
    let serving = tokio::spawn(async move {
        service
            .serve_until(async {
                let _ = stopped.await;
            })
            .await
    });
    wait_until_serving(address).await;

    // `/health` 报告 ready 说明 serve 阶段的挂载已完成；在发出关停信号前取样，
    // 避免把关停引起的退役状态计入清单。
    let ids = loader
        .entries()
        .into_iter()
        .map(|entry| entry.plugin_name.to_string())
        .collect();
    RunningHost {
        ids,
        routes: normalize_routes(inventory.await.unwrap().unwrap()),
        stop: Some(stop),
        serving,
    }
}

fn normalize_routes(routes: Vec<RegisteredRoute>) -> Vec<(String, String, String)> {
    let mut routes: Vec<_> = routes
        .into_iter()
        .map(|route| {
            (
                route.method.to_string(),
                route.path.to_string(),
                route.plugin_name.to_string(),
            )
        })
        .collect();
    routes.sort_unstable();
    routes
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

async fn shutdown(host: RunningHost, label: &str) {
    let RunningHost {
        stop, mut serving, ..
    } = host;
    if let Some(stop) = stop {
        let _ = stop.send(());
    }
    let result = timeout(DEADLINE, &mut serving)
        .await
        .unwrap_or_else(|_| panic!("{label} did not stop within {DEADLINE:?}"))
        .unwrap_or_else(|error| panic!("{label} serve task panicked: {error}"));
    assert!(result.is_ok(), "{label} must shut down cleanly: {result:?}");
}

#[tokio::test]
async fn default_plugin_inventory_is_identical_across_hosts() {
    let host_a_dir = tempfile::tempdir().unwrap();
    let host_b_dir = tempfile::tempdir().unwrap();
    let host_c_dir = tempfile::tempdir().unwrap();

    let host_a = start_default(host_a_dir.path()).await;
    let host_b = start_with_marker(host_b_dir.path()).await;
    let host_c = start_default(host_c_dir.path()).await;

    let a = host_a.ids.clone();
    let b = host_b.ids.clone();
    let c = host_c.ids.clone();
    assert!(
        !host_a.routes.is_empty(),
        "expected active plugin registrations"
    );
    assert_eq!(host_a.routes, host_b.routes);
    assert_eq!(host_a.routes, host_c.routes);

    let product_dir = tempfile::tempdir().unwrap();
    let mut request = AssemblyRequest::new(
        product_dir.path().canonicalize().unwrap(),
        "127.0.0.1:0".parse().unwrap(),
        "cross-host-default-token",
    );
    let inventory = request.observe_route_inventory();
    let product = timeout(DEADLINE, assemble(request)).await.unwrap().unwrap();
    let product_routes = normalize_routes(inventory.await.unwrap().unwrap());
    assert_eq!(host_a.routes, product_routes);
    timeout(DEADLINE, product.shutdown(ShutdownReason::Requested))
        .await
        .unwrap()
        .unwrap();
    let default_routes = host_a.routes.clone();

    shutdown(host_a, "host A").await;
    shutdown(host_b, "host B").await;
    shutdown(host_c, "host C").await;

    assert!(!a.is_empty(), "default host must mount plugins");
    assert!(
        a.contains(KNOWN_DEFAULT_PLUGIN),
        "default host must include {KNOWN_DEFAULT_PLUGIN}, saw {a:?}"
    );

    let mut expected_b = a.clone();
    assert!(
        expected_b.insert(MARKER_PLUGIN_ID.to_string()),
        "the appended plugin must not already be part of the default inventory"
    );
    assert_eq!(
        b, expected_b,
        "host B must be the default inventory plus exactly the appended plugin"
    );

    assert_eq!(c, a, "two default hosts must mount the same plugin set");
    println!(
        "{}",
        serde_json::json!({
            "default_host": {
                "plugin_names": a,
                "registered_plugin_routes": default_routes,
                "outcome": "stopped",
            },
            "second_default_host": {"plugin_names": c, "outcome": "stopped"},
            "host_with_append": {"plugin_names": b, "outcome": "stopped"},
            "public_assembly_host": {
                "registered_plugin_routes": product_routes,
                "outcome": "stopped",
            },
        })
    );
}

#[tokio::test]
async fn early_plan_failure_closes_route_observation() {
    let dir = tempfile::tempdir().unwrap();
    let mut request = AssemblyRequest::new(
        dir.path().canonicalize().unwrap(),
        "127.0.0.1:0".parse().unwrap(),
        "cross-host-default-token",
    )
    .with_assembly(HostAssembly::default().with_replacement("test.missing-slot", MountMarker));
    let inventory = request.observe_route_inventory();
    assert!(matches!(
        assemble(request).await,
        Err(AssembleError::Plan(_))
    ));
    assert!(inventory.await.is_err());
}

#[tokio::test]
async fn occupied_listener_has_the_same_error_kind_across_hosts() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().canonicalize().unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let token = "cross-host-default-token";

    let default = timeout(DEADLINE, LocalService::open(&path, address, token))
        .await
        .unwrap();
    let Err(default) = default else {
        panic!("default host opened an already occupied address");
    };
    let mut request = AssemblyRequest::new(&path, address, token);
    let routes = request.observe_route_inventory();
    let product = timeout(DEADLINE, assemble(request)).await.unwrap();
    let Err(AssembleError::Open(product)) = product else {
        panic!("public assembly did not report an open error");
    };
    assert_eq!(default.kind(), io::ErrorKind::AddrInUse);
    assert_eq!(product.kind(), default.kind());
    assert!(routes.await.is_err());

    drop(listener);
    let retry = timeout(
        DEADLINE,
        assemble(AssemblyRequest::new(&path, address, token)),
    )
    .await
    .unwrap()
    .unwrap();
    timeout(DEADLINE, retry.shutdown(ShutdownReason::Requested))
        .await
        .unwrap()
        .unwrap();
    assert!(std::net::TcpListener::bind(address).is_ok());
    println!("occupied_listener default=AddrInUse public_assembly=Open(AddrInUse) retry=stopped");
}

#[tokio::test]
async fn failed_status_publication_releases_both_hosts() {
    use core_bootstrap::ShutdownError;
    use core_runtime_services::shutdown::LifecyclePhase;

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().canonicalize().unwrap();
    let token = "cross-host-default-token";
    let status = path.join("service-status.json");
    let expected = ShutdownError::Failed(LifecyclePhase::ReleaseInstance);

    let service = LocalService::open(&path, "127.0.0.1:0".parse().unwrap(), token)
        .await
        .unwrap();
    let address = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let driver = tokio::spawn(service.serve_until(async move {
        let _ = stopped.await;
    }));
    wait_until_serving(address).await;
    std::fs::remove_file(&status).unwrap();
    std::fs::create_dir(&status).unwrap();
    stop.send(()).unwrap();
    let default_error = timeout(DEADLINE, driver)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert!(
        default_error
            .to_string()
            .starts_with(&format!("{expected}: "))
    );
    assert!(std::net::TcpListener::bind(address).is_ok());
    std::fs::remove_dir(&status).unwrap();

    let request = || AssemblyRequest::new(&path, address, token);
    let product = timeout(DEADLINE, assemble(request()))
        .await
        .unwrap()
        .unwrap();
    std::fs::remove_file(&status).unwrap();
    std::fs::create_dir(&status).unwrap();
    assert_eq!(
        timeout(DEADLINE, product.shutdown(ShutdownReason::Requested))
            .await
            .unwrap(),
        Err(expected)
    );
    assert_eq!(
        timeout(DEADLINE, product.wait()).await.unwrap(),
        Err(expected)
    );
    assert!(std::net::TcpListener::bind(address).is_ok());
    std::fs::remove_dir(&status).unwrap();
    let retry = timeout(DEADLINE, assemble(request()))
        .await
        .unwrap()
        .unwrap();
    timeout(DEADLINE, retry.shutdown(ShutdownReason::Requested))
        .await
        .unwrap()
        .unwrap();
    println!(
        "failed_shutdown default=ReleaseInstance public_assembly=ReleaseInstance retry=stopped"
    );
}
