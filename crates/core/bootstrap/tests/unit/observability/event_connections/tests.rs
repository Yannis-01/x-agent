//! 验证实际 OTLP 回环采集器接收打开和关闭后的活动连接数。

use super::{Connections, Transport};
use crate::observability::{config, providers::Providers};
use opentelemetry::metrics::MeterProvider;
use opentelemetry_proto::tonic::{
    collector::metrics::v1::{
        ExportMetricsServiceRequest, ExportMetricsServiceResponse,
        metrics_service_server::{MetricsService, MetricsServiceServer},
    },
    common::v1::any_value,
    metrics::v1::{metric::Data, number_data_point::Value},
};
use std::{collections::BTreeMap, env, time::Duration};
use tokio::{net::TcpListener, sync::mpsc, time::timeout};
use tokio_stream::wrappers::TcpListenerStream;
use tonic::{Request, Response, Status, transport::Server};

#[test]
fn every_transport_counts_initial_open_and_reconnect_separately_from_active() {
    static CONNECTIONS: Connections = Connections::new();
    for transport in Transport::ALL {
        let counts = &CONNECTIONS.0[transport as usize];
        let snapshot = || {
            (
                counts.active.load(std::sync::atomic::Ordering::Relaxed),
                counts.opened.load(std::sync::atomic::Ordering::Relaxed),
            )
        };
        assert_eq!(snapshot(), (0, 0));
        let first = CONNECTIONS.connect(transport);
        assert_eq!(snapshot(), (1, 1));
        drop(first);
        assert_eq!(snapshot(), (0, 1));
        let reconnected = CONNECTIONS.connect(transport);
        assert_eq!(snapshot(), (1, 2));
        drop(reconnected);
        assert_eq!(snapshot(), (0, 2));
    }
}

#[derive(Clone)]
struct Collector(mpsc::UnboundedSender<BTreeMap<String, i64>>);

#[tonic::async_trait]
impl MetricsService for Collector {
    async fn export(
        &self,
        request: Request<ExportMetricsServiceRequest>,
    ) -> Result<Response<ExportMetricsServiceResponse>, Status> {
        let data = request
            .into_inner()
            .resource_metrics
            .into_iter()
            .flat_map(|resource| resource.scope_metrics)
            .flat_map(|scope| scope.metrics)
            .find(|metric| metric.name == "codeagent.events.active_connections")
            .and_then(|metric| metric.data);
        if let Some(Data::Sum(sum)) = data {
            assert!(!sum.is_monotonic);
            let counts = sum
                .data_points
                .into_iter()
                .map(|point| {
                    let [attribute] = point.attributes.as_slice() else {
                        panic!("每个样本仅报告一个传输类型");
                    };
                    assert_eq!(attribute.key, "transport");
                    let Some(any_value::Value::StringValue(transport)) = attribute
                        .value
                        .as_ref()
                        .and_then(|value| value.value.as_ref())
                    else {
                        panic!("缺少传输类型");
                    };
                    let Some(Value::AsInt(count)) = point.value else {
                        panic!("缺少连接数");
                    };
                    (transport.clone(), count)
                })
                .collect();
            let _ = self.0.send(counts);
        }
        Ok(Response::new(ExportMetricsServiceResponse::default()))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn exports_live_connection_counts_by_transport_and_returns_to_zero() {
    static CONNECTIONS: Connections = Connections::new();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let (sent, mut samples) = mpsc::unbounded_channel();
    let collector = tokio::spawn(
        Server::builder()
            .add_service(MetricsServiceServer::new(Collector(sent)))
            .serve_with_incoming(TcpListenerStream::new(listener)),
    );
    let providers = config::configure(
        |key| match key {
            config::ENDPOINT => Ok(endpoint.clone()),
            _ => Err(env::VarError::NotPresent),
        },
        |config| Providers::new(config, Default::default()),
    )
    .unwrap()
    .unwrap()
    .unwrap();
    CONNECTIONS.install(&providers.metrics.meter("codeagent"));

    let sse = CONNECTIONS
        .connect(Transport::Sse)
        .bind_stream(futures_util::stream::pending::<()>());
    let native = CONNECTIONS.connect(Transport::NativeWebSocket);
    let native_task = tokio::spawn(async move {
        let _native = native;
        std::future::pending::<()>().await;
    });
    let browser = CONNECTIONS.connect(Transport::BrowserWebSocket);
    let extra = (0..32)
        .map(|_| CONNECTIONS.connect(Transport::Sse))
        .collect::<Vec<_>>();
    let expected_counts = |sse, native, browser| {
        BTreeMap::from([
            ("sse".into(), sse),
            ("native_websocket".into(), native),
            ("browser_websocket".into(), browser),
        ])
    };
    flush(&providers).await;
    assert_eq!(receive(&mut samples).await, expected_counts(33, 1, 1));
    native_task.abort();
    assert!(native_task.await.unwrap_err().is_cancelled());
    flush(&providers).await;
    assert_eq!(receive(&mut samples).await, expected_counts(33, 0, 1));
    drop(browser);
    flush(&providers).await;
    assert_eq!(receive(&mut samples).await, expected_counts(33, 0, 0));
    // SSE 响应体从未被轮询。直接丢弃响应体也必须注销连接。
    drop((sse, extra));
    flush(&providers).await;
    assert_eq!(receive(&mut samples).await, expected_counts(0, 0, 0));
    tokio::task::spawn_blocking(move || providers.shutdown())
        .await
        .unwrap();
    collector.abort();
}

async fn flush(providers: &Providers) {
    let metrics = providers.metrics.clone();
    tokio::task::spawn_blocking(move || metrics.force_flush())
        .await
        .unwrap()
        .unwrap();
}

async fn receive(
    samples: &mut mpsc::UnboundedReceiver<BTreeMap<String, i64>>,
) -> BTreeMap<String, i64> {
    timeout(Duration::from_secs(3), samples.recv())
        .await
        .unwrap()
        .unwrap()
}
