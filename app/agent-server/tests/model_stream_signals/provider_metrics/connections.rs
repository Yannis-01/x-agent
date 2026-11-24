//! 用生产服务和真实回环连接验证建立次数与活动数独立。

use super::*;
use futures_util::{SinkExt, StreamExt};
use opentelemetry_proto::tonic::{
    common::v1::any_value,
    metrics::v1::{AggregationTemporality, number_data_point::Value as Measurement},
};
use std::collections::BTreeMap;
use tokio_tungstenite::{
    connect_async,
    tungstenite::{Message, client::IntoClientRequest},
};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn connection_counter_increases_on_reconnect_and_not_on_resubscribe() {
    let (endpoint, mut received, collector) = start_collector().await;
    let data = tempfile::tempdir().unwrap();
    let model = model::Model::start().await;
    let mut service = FixtureService::start(data.path(), model.address, &endpoint);
    let addr = service.address(data.path()).await;
    create_session(addr, SESSION).await;
    let origin = format!("http://{addr}");
    let code = wire::post(addr, "/api/v1/auth/browser/issue", LAUNCHER, json!({}), 201).await;
    let browser = wire::post_with_headers(
        addr,
        "/api/v1/auth/browser/redeem",
        LAUNCHER,
        json!({"device_id":code["device_id"], "nonce":code["nonce"]}),
        200,
        &[("Origin", &origin)],
    )
    .await;

    for _ in 0..2 {
        let sse = Sse::open(addr, SESSION, LAUNCHER, 0, None).await;
        let mut socket = ws(addr, SESSION, LAUNCHER, 0).await;
        connect_and_close_browser(addr, &origin, &browser).await;
        for _ in 0..2 {
            socket
                .send(Message::Text(
                    json!({"type":"subscribe","payload":{"session_id":SESSION,"cursor":format!("{SESSION}:0")}})
                        .to_string()
                        .into(),
                ))
                .await
                .unwrap();
            loop {
                let frame = ws_frame(&mut socket).await;
                if frame.body["type"] == "snapshot" {
                    assert_eq!(frame.body["payload"]["cursor"], format!("{SESSION}:0"));
                    break;
                }
            }
        }
        socket.close(None).await.unwrap();
        drop((socket, sse));
    }

    request_stop(addr).await;
    service.wait().await;
    let mut exported = timeout(DEADLINE, received.recv()).await.unwrap().unwrap();
    while let Ok(newer) = received.try_recv() {
        exported = newer;
    }
    let counts = |name, monotonic| {
        let metric = data_sets(&exported)
            .find(|metric| metric.name == name)
            .unwrap_or_else(|| panic!("Collector 没有收到 {name}"));
        let Some(Data::Sum(sum)) = &metric.data else {
            panic!("{name} 缺少求和时序");
        };
        assert_eq!(sum.is_monotonic, monotonic);
        assert_eq!(
            sum.aggregation_temporality,
            AggregationTemporality::Cumulative as i32
        );
        sum.data_points
            .iter()
            .map(|point| {
                let [label] = point.attributes.as_slice() else {
                    panic!("只允许传输标签");
                };
                assert_eq!(label.key, "transport");
                let Some(any_value::Value::StringValue(transport)) =
                    label.value.as_ref().and_then(|value| value.value.as_ref())
                else {
                    panic!("缺少传输类型");
                };
                let Some(Measurement::AsInt(count)) = point.value else {
                    panic!("缺少整数计数");
                };
                (transport.as_str(), count)
            })
            .collect::<BTreeMap<_, _>>()
    };
    assert_eq!(
        counts("codeagent.events.connections_opened", true),
        BTreeMap::from([
            ("sse", 2),
            ("native_websocket", 2),
            ("browser_websocket", 2)
        ])
    );
    assert_eq!(
        counts("codeagent.events.active_connections", false),
        BTreeMap::from([
            ("sse", 0),
            ("native_websocket", 0),
            ("browser_websocket", 0)
        ])
    );
    collector.abort();
}

async fn connect_and_close_browser(addr: SocketAddr, origin: &str, browser: &Value) {
    let ticket = wire::post_with_headers(
        addr,
        &format!("/api/v1/sessions/{SESSION}/events/ws-ticket"),
        browser["token"].as_str().unwrap(),
        json!({}),
        200,
        &[
            ("Origin", origin),
            ("X-CodeAgent-CSRF", browser["csrf_token"].as_str().unwrap()),
        ],
    )
    .await;
    let mut request = format!("ws://{addr}/api/v1/sessions/{SESSION}/events/browser-ws")
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("origin", origin.parse().unwrap());
    let subprotocol = format!(
        "codeagent.v1, ticket.{}",
        ticket["ticket"].as_str().unwrap()
    );
    request
        .headers_mut()
        .insert("sec-websocket-protocol", subprotocol.parse().unwrap());
    timeout(DEADLINE, async {
        let (mut socket, response) = connect_async(request).await.unwrap();
        assert_eq!(response.headers()["sec-websocket-protocol"], "codeagent.v1");
        socket.close(None).await.unwrap();
        // 从真实服务器收到关闭回执，确认升级后的事件任务已运行。
        while let Some(frame) = socket.next().await {
            if frame.unwrap().is_close() {
                return;
            }
        }
        panic!("缺少浏览器 WebSocket 关闭回执");
    })
    .await
    .unwrap();
}
