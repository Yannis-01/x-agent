use agent_edge::EdgePlugin;
use agent_edge_contracts::EdgeService;
use axum::{
    Router,
    extract::ws::WebSocketUpgrade,
    response::{Sse, sse::Event},
    routing::get,
};
use cordis_kernel::{PreparedPlugin, Runtime};
use std::{convert::Infallible, future::pending, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    time::timeout,
};

#[tokio::test]
async fn retirement_closes_sse_and_upgraded_websocket_before_drain_finishes() {
    for websocket in [false, true] {
        let runtime = Runtime::new(tokio::runtime::Handle::current());
        let ctx = runtime.context();
        let fiber = ctx
            .spawn(PreparedPlugin::prepare(EdgePlugin, ()).unwrap())
            .await
            .unwrap();
        let service = ctx.try_service::<EdgeService>().unwrap();
        let router = Router::new()
            .route(
                "/sse",
                get(|| async {
                    Sse::new(
                        futures_util::stream::once(async {
                            Ok::<_, Infallible>(Event::default().data("ready"))
                        })
                        .chain(futures_util::stream::pending()),
                    )
                }),
            )
            .route(
                "/ws",
                get(
                    |ws: WebSocketUpgrade,
                     axum::Extension(generation): axum::Extension<
                        agent_edge_contracts::EdgeCancellation,
                    >| async {
                        ws.on_upgrade(|socket| async move {
                            let _socket = socket;
                            // 仅等待应用事件的处理器也必须响应代次取消。
                            generation.cancelled().await;
                        })
                    },
                ),
            );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let edge = service.clone();
        let serving = tokio::spawn(async move { edge.serve(listener, router, pending()).await });
        let mut client = TcpStream::connect(address).await.unwrap();
        let request = if websocket {
            "GET /ws HTTP/1.1\r\nHost: localhost\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n"
        } else {
            "GET /sse HTTP/1.1\r\nHost: localhost\r\n\r\n"
        };
        client.write_all(request.as_bytes()).await.unwrap();
        let mut headers = Vec::new();
        timeout(Duration::from_secs(2), async {
            while !headers.ends_with(b"\r\n\r\n") {
                headers.push(client.read_u8().await.unwrap());
            }
        })
        .await
        .unwrap();
        assert!(String::from_utf8_lossy(&headers).contains(if websocket { "101" } else { "200" }));
        timeout(Duration::from_secs(2), fiber.dispose())
            .await
            .unwrap()
            .unwrap();
        timeout(Duration::from_secs(2), client.read_to_end(&mut Vec::new()))
            .await
            .unwrap()
            .unwrap();
        timeout(Duration::from_secs(2), serving)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(
            service
                .serve(
                    TcpListener::bind("127.0.0.1:0").await.unwrap(),
                    Router::new(),
                    pending()
                )
                .await
                .is_err()
        );
    }
}
use futures_util::StreamExt;
