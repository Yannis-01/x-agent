use axum::Router;
use codeagent_plugin_http_server::{
    HttpRegistrar, HttpServerPlugin, HttpServerService, ManagedWebSocketUpgrade, Method,
};
use cordis_plugin_sdk::sdk::PropertyContextExt as _;
use cordis_plugin_sdk::{Plugin, PluginRunContext, Runtime};
use std::{convert::Infallible, future::pending, io, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::TcpStream,
    sync::{Notify, oneshot},
    time::timeout,
};

struct SocketPlugin {
    started: Arc<Notify>,
    dropped: Arc<Notify>,
}

struct HandlerGuard(Arc<Notify>);

impl Drop for HandlerGuard {
    fn drop(&mut self) {
        self.0.notify_one();
    }
}

impl Plugin for SocketPlugin {
    type Config = HttpRegistrar;
    type Input = HttpRegistrar;
    type PrepareError = Infallible;
    type ApplyError = io::Error;
    fn name(&self) -> &str {
        "test.idle_socket"
    }
    fn prepare(&self, http: HttpRegistrar) -> Result<HttpRegistrar, Infallible> {
        Ok(http)
    }
    async fn apply(&self, ctx: PluginRunContext, http: &HttpRegistrar) -> io::Result<()> {
        let started = self.started.clone();
        let dropped = self.dropped.clone();
        http.register(
            &ctx,
            Method::GET,
            "/ws",
            move |upgrade: ManagedWebSocketUpgrade| async move {
                upgrade.on_upgrade(move |socket| async move {
                    let _guard = HandlerGuard(dropped);
                    started.notify_one();
                    pending::<()>().await;
                    drop(socket);
                })
            },
        )
    }
}

#[tokio::test]
async fn unloading_route_joins_idle_upgrade() {
    check_upgrade(Shutdown::Route).await;
}

#[tokio::test]
async fn retiring_http_joins_idle_upgrade() {
    check_upgrade(Shutdown::Server).await;
}

#[tokio::test]
async fn ordinary_stop_joins_idle_upgrade() {
    check_upgrade(Shutdown::Stop).await;
}

enum Shutdown {
    Route,
    Server,
    Stop,
}

async fn check_upgrade(shutdown: Shutdown) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let server = ctx
        .plugin(
            HttpServerPlugin::bind("127.0.0.1:0".parse().unwrap()).unwrap(),
            (),
        )
        .await
        .unwrap();
    server.ready().await.unwrap();
    let http = ctx
        .reflect()
        .get::<HttpServerService>(cordis_plugin_sdk::ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    let addr = http.0.local_addr().unwrap();
    let (registrar, mount) = http.0.registrar().unwrap();
    let started = Arc::new(Notify::new());
    let dropped = Arc::new(Notify::new());
    let route = Arc::new(
        ctx.plugin(
            SocketPlugin {
                started: started.clone(),
                dropped: dropped.clone(),
            },
            registrar,
        )
        .await
        .unwrap(),
    );
    mount.bind(&route);
    route.ready().await.unwrap();
    let app = http.0.clone().with_plugin_routes(Router::new());
    let (stop, stopped) = oneshot::channel::<()>();
    let serving = tokio::spawn(async move {
        http.0
            .serve(
                app,
                Box::pin(async {
                    let _ = stopped.await;
                }),
            )
            .await
    });
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream.write_all(b"GET /ws HTTP/1.1\r\nHost: localhost\r\nConnection: upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n").await.unwrap();
    let mut client = BufReader::new(stream);
    let mut line = String::new();
    timeout(Duration::from_secs(3), client.read_line(&mut line))
        .await
        .unwrap()
        .unwrap();
    assert!(line.starts_with("HTTP/1.1 101"), "{line}");
    timeout(Duration::from_secs(3), started.notified())
        .await
        .unwrap();
    match shutdown {
        Shutdown::Route => {
            timeout(Duration::from_secs(3), route.dispose())
                .await
                .unwrap()
                .unwrap();
        }
        Shutdown::Server => {
            timeout(Duration::from_secs(3), server.dispose())
                .await
                .unwrap()
                .unwrap();
        }
        Shutdown::Stop => {
            stop.send(()).unwrap();
            timeout(Duration::from_secs(3), serving)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
        }
    }
    // Cleanup must already have run when disposal/serve returns.
    assert!(futures_util::FutureExt::now_or_never(dropped.notified()).is_some());
    if !matches!(shutdown, Shutdown::Server) {
        server.dispose().await.unwrap();
    }
}
