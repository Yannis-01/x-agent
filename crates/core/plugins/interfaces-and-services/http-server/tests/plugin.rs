use axum::Router;
use cordis_plugin_sdk::{PreparedPlugin, Runtime};
use std::{future::pending, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};

#[tokio::test]
async fn http_server_retirement_releases_its_port_even_with_a_retained_service() {
    use codeagent_plugin_http_server::{HttpServerPlugin, HttpServerService};

    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let plugin = HttpServerPlugin::bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let fiber = ctx
        .spawn(PreparedPlugin::prepare(plugin, ()).unwrap())
        .await
        .unwrap();
    let original = ctx
        .get::<HttpServerService>()
        .unwrap()
        .trace(ctx.clone())
        .original()
        .clone();
    let addr = original.0.local_addr().unwrap();

    // Stop once before serving, then use the same port on the new generation.
    timeout(Duration::from_secs(3), fiber.restart())
        .await
        .unwrap()
        .unwrap();
    assert!(original.0.registrar().is_err());
    assert!(original.0.listener_lease().is_err());
    let current = ctx
        .get::<HttpServerService>()
        .unwrap()
        .trace(ctx.clone())
        .original()
        .clone();
    assert_eq!(current.0.local_addr().unwrap(), addr);

    let router = current.0.clone().with_plugin_routes(Router::new());
    let http = current.clone();
    let serving = tokio::spawn(async move { http.0.serve(router, Box::pin(pending())).await });
    let mut client = TcpStream::connect(addr).await.unwrap();
    client
        .write_all(b"GET /missing HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut response = String::new();
    timeout(Duration::from_secs(3), client.read_to_string(&mut response))
        .await
        .unwrap()
        .unwrap();
    assert!(response.starts_with("HTTP/1.1 404"));
    assert!(response.contains("server.route_not_found"));

    timeout(Duration::from_secs(3), fiber.dispose())
        .await
        .unwrap()
        .unwrap();
    assert!(current.0.registrar().is_err());
    assert!(TcpStream::connect(addr).await.is_err());
    timeout(Duration::from_secs(3), serving)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn retirement_closes_an_idle_event_stream_without_edge() {
    check_idle_event_stream(true).await;
}

#[tokio::test]
async fn ordinary_stop_closes_idle_sse_and_drains_an_admitted_write() {
    check_idle_event_stream(false).await;
}

async fn check_idle_event_stream(retire: bool) {
    use axum::{
        response::{Sse, sse::Event},
        routing::get,
    };
    use codeagent_plugin_http_server::{HttpServerPlugin, HttpServerService};
    use futures_util::{StreamExt, stream};
    use std::convert::Infallible;

    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let fiber = ctx
        .plugin(
            HttpServerPlugin::bind("127.0.0.1:0".parse().unwrap()).unwrap(),
            (),
        )
        .await
        .unwrap();
    fiber.ready().await.unwrap();
    let http = ctx
        .get::<HttpServerService>()
        .unwrap()
        .call(|service, _| service.0.clone())
        .unwrap();
    let address = http.local_addr().unwrap();
    let app = Router::new().route(
        "/events",
        get(|| async {
            Sse::new(
                stream::once(async { Ok::<_, Infallible>(Event::default().data("connected")) })
                    .chain(stream::pending()),
            )
        }),
    );
    let admitted = std::sync::Arc::new(tokio::sync::Notify::new());
    let finish = std::sync::Arc::new(tokio::sync::Notify::new());
    let app = app.route(
        "/write",
        axum::routing::post({
            let admitted = admitted.clone();
            let finish = finish.clone();
            move || async move {
                admitted.notify_one();
                finish.notified().await;
                "committed"
            }
        }),
    );
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let serving = tokio::spawn(async move {
        http.serve(
            app,
            Box::pin(async {
                let _ = stopped.await;
            }),
        )
        .await
    });
    let mut client = TcpStream::connect(address).await.unwrap();
    client
        .write_all(b"GET /events HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .await
        .unwrap();
    timeout(Duration::from_secs(3), async {
        let mut bytes = Vec::new();
        while !bytes.ends_with(b"connected") {
            bytes.push(client.read_u8().await.unwrap());
        }
    })
    .await
    .unwrap();

    let mut write = None;
    if retire {
        timeout(Duration::from_secs(3), fiber.dispose())
            .await
            .unwrap()
            .unwrap();
    } else {
        let mut socket = TcpStream::connect(address).await.unwrap();
        socket.write_all(b"POST /write HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: 0\r\n\r\n").await.unwrap();
        timeout(Duration::from_secs(3), admitted.notified())
            .await
            .unwrap();
        write = Some(socket);
        stop.send(()).unwrap();
    }
    timeout(Duration::from_secs(3), client.read_to_end(&mut Vec::new()))
        .await
        .unwrap()
        .unwrap();
    if let Some(mut write) = write {
        assert!(!serving.is_finished());
        finish.notify_one();
        let mut response = String::new();
        timeout(Duration::from_secs(3), write.read_to_string(&mut response))
            .await
            .unwrap()
            .unwrap();
        assert!(response.starts_with("HTTP/1.1 200") && response.ends_with("committed"));
    }
    timeout(Duration::from_secs(3), serving)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    if !retire {
        fiber.dispose().await.unwrap();
    }
}

#[test]
fn occupied_loopback_port_reports_bind_failure_and_can_be_reused() {
    use codeagent_plugin_http_server::HttpServerPlugin;
    use std::io::ErrorKind;
    use std::net::TcpListener;

    let occupied = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    let addr = occupied.local_addr().unwrap();
    assert!(
        matches!(HttpServerPlugin::bind(addr), Err(error) if error.kind() == ErrorKind::AddrInUse)
    );
    drop(occupied);
    let reservation = HttpServerPlugin::bind(addr).unwrap();
    drop(reservation);
    TcpListener::bind(addr).unwrap();
}
