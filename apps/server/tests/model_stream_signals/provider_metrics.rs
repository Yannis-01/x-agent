//! 真实服务进程、流式 Provider 和回环 OTLP Collector 的联合回归。

use super::*;
use opentelemetry_proto::tonic::{
    collector::metrics::v1::{
        ExportMetricsServiceRequest, ExportMetricsServiceResponse,
        metrics_service_server::{MetricsService, MetricsServiceServer},
    },
    metrics::v1::{HistogramDataPoint, metric::Data},
};
use std::{
    fs,
    path::PathBuf,
    process::{Child, Command, Stdio},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    sync::mpsc::{self, UnboundedSender},
};
use tokio_stream::wrappers::TcpListenerStream;
use tonic::{Request, Response, Status, transport::Server};

const FIRST: &str = "codeagent.provider.stream.time_to_first_token";
const RATE: &str = "codeagent.provider.stream.output_tokens_per_second";
const DATA_MARKER: &str = "fixture-private-provider-content";
const MODEL_MARKER: &str = "fixture-private-model-identifier";

#[path = "provider_metrics/connections.rs"]
mod connections;
#[path = "provider_metrics/tools.rs"]
mod tools;
#[path = "provider_metrics/turns.rs"]
mod turns;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn streaming_provider_exports_first_token_latency_and_measured_throughput() {
    let metrics = collect_stream_metrics(true).await;
    turns::assert_turn_terminal(&metrics, "completed");
    turns::assert_model_steps(&metrics, "completed", 1.0);
    let first = histogram(&metrics, FIRST, "s");
    let flow = histogram(&metrics, RATE, "{token}/s");
    let elapsed = first.sum.unwrap();
    let rate = flow.sum.unwrap();
    assert!(elapsed >= 0.02 && elapsed.is_finite(), "{elapsed}");
    assert!(rate > 0.0 && rate.is_finite(), "{rate}");
    // 用量回执上报 3 个输出 Token。完整调用耗时覆盖首片等待以及末片间的停顿。
    assert!(3.0 / rate >= elapsed + 0.02, "{elapsed}, {rate}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interrupted_stream_records_first_token_and_omits_unsettled_throughput() {
    let metrics = collect_stream_metrics(false).await;
    turns::assert_turn_terminal(&metrics, "failed");
    turns::assert_model_steps(&metrics, "failed", 1.0);
    let first = histogram(&metrics, FIRST, "s");
    assert!(first.sum.unwrap() >= 0.02);
    assert!(data_sets(&metrics).all(|metric| metric.name != RATE));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn flaghub_configuration_controls_otlp_on_the_normal_server_entry() {
    for disabled in [false, true] {
        let (endpoint, mut received, collector) = start_collector().await;
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().canonicalize().unwrap();
        let cache = dir.join(".cac").join("feature-flag-cache.json");
        let (release, ready) = tokio::sync::watch::channel(false);
        let app = axum::Router::new()
            .route("/ff/config/version", axum::routing::get(async || {
                axum::Json(serde_json::json!({"data": 1}))
            }))
            .route("/ff/config", axum::routing::get(move || {
                let mut ready = ready.clone();
                async move {
                    ready.wait_for(|ready| *ready).await.unwrap();
                    axum::Json(serde_json::json!({"data": {
                        "version": 1,
                        "features": {
                            "DISABLE_NONESSENTIAL_TRAFFIC": {
                                "defaultValue": disabled.to_string(), "valueType": "boolean", "rules": []
                            }
                        },
                        "savedGroups": {}
                    }}))
                }
            }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let backend = format!("http://{}", listener.local_addr().unwrap());
        let flaghub = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let model = model::Model::start().await;
        let mut service =
            FixtureService::start_with_options(&dir, model.address, &endpoint, |command| {
                command
                    .env("HOME", &dir)
                    .env("USERPROFILE", &dir)
                    .env("FF_API_BASE_URL", &backend)
                    .env("FF_SDK_KEY", "collector-fixture-key")
                    .env("CODEAGENT3_INTERNAL_FC_OVERRIDES", "{}");
            });
        let addr = service.address(&dir).await;
        assert!(!cache.exists());
        release.send(true).unwrap();
        timeout(DEADLINE, async {
            while !cache.is_file() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        create_session(addr, SESSION).await;
        request_stop(addr).await;
        service.wait().await;
        if disabled {
            assert!(
                matches!(
                    received.try_recv(),
                    Err(tokio::sync::mpsc::error::TryRecvError::Empty)
                ),
                "disabled Core published OTLP metrics"
            );
        } else {
            assert!(
                received.try_recv().is_ok(),
                "no OTLP metrics in the control process"
            );
        }
        collector.abort();
        flaghub.abort();
    }
}

async fn collect_stream_metrics(completed: bool) -> ExportMetricsServiceRequest {
    let (endpoint, mut received, collector) = start_collector().await;
    let directory = tempfile::tempdir().unwrap();
    let mut model = model::Model::start().await;
    let mut service = FixtureService::start(directory.path(), model.address, &endpoint);
    let addr = service.address(directory.path()).await;
    create_session(addr, SESSION).await;
    let mut sse = Sse::open(addr, SESSION, LAUNCHER, 0, None).await;
    let turn = submit(addr).await;
    model.entered().await;
    tokio::time::sleep(Duration::from_millis(30)).await;
    model.token(DATA_MARKER).await;
    // 等到消费者收到首片，再推进模型。这样既验证生产 sink 转发，也固定采样顺序。
    loop {
        let frame = sse.next().await;
        if frame.body["event_type"] == "Token" {
            assert_eq!(frame.body["turn_id"], turn);
            assert_eq!(frame.body["payload"]["text"], DATA_MARKER);
            break;
        }
    }
    if completed {
        tokio::time::sleep(Duration::from_millis(30)).await;
        model.token("second visible delta").await;
        model.finish().await;
    } else {
        model.disconnect();
    }
    let terminal = if completed {
        "TurnCompleted"
    } else {
        "TurnFailed"
    };
    while sse.next().await.body["event_type"] != terminal {}
    drop(sse);
    request_stop(addr).await;
    service.wait().await;
    let exported = timeout(DEADLINE, received.recv()).await.unwrap().unwrap();
    let encoded = format!("{exported:?}");
    for private in [DATA_MARKER, MODEL_MARKER, LAUNCHER, SESSION, &turn] {
        assert!(!encoded.contains(private), "OTLP 指标包含业务内容或标识");
    }
    collector.abort();
    exported
}

async fn start_collector() -> (
    String,
    mpsc::UnboundedReceiver<ExportMetricsServiceRequest>,
    JoinHandle<Result<(), tonic::transport::Error>>,
) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let (send, received) = mpsc::unbounded_channel();
    let collector = tokio::spawn(
        Server::builder()
            .add_service(MetricsServiceServer::new(Collector(send)))
            .serve_with_incoming(TcpListenerStream::new(listener)),
    );
    (endpoint, received, collector)
}

async fn request_stop(addr: SocketAddr) {
    timeout(DEADLINE, async {
        let mut socket = BufReader::new(tokio::net::TcpStream::connect(addr).await.unwrap());
        let body = r#"{"confirm":true}"#;
        socket.get_mut().write_all(format!(
            "POST /api/v1/status/stop HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {LAUNCHER}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len()
        ).as_bytes()).await.unwrap();
        let mut status = String::new();
        socket.read_line(&mut status).await.unwrap();
        assert!(status.starts_with("HTTP/1.1 202"), "{status}");
    }).await.unwrap();
}

fn data_sets(
    record: &ExportMetricsServiceRequest,
) -> impl Iterator<Item = &opentelemetry_proto::tonic::metrics::v1::Metric> {
    record
        .resource_metrics
        .iter()
        .flat_map(|resource| &resource.scope_metrics)
        .flat_map(|scope| &scope.metrics)
}

fn histogram<'a>(
    record: &'a ExportMetricsServiceRequest,
    name: &str,
    unit: &str,
) -> &'a HistogramDataPoint {
    let metric = data_sets(record)
        .find(|metric| metric.name == name)
        .unwrap_or_else(|| panic!("Collector 没有收到 {name}"));
    assert_eq!(metric.unit, unit);
    let Some(Data::Histogram(histogram)) = &metric.data else {
        panic!("{name} 不是直方图");
    };
    let [point] = histogram.data_points.as_slice() else {
        panic!("{name} 有非预期的时序");
    };
    assert!(point.attributes.is_empty());
    assert!(point.exemplars.is_empty());
    assert_eq!(point.count, 1);
    point
}

#[derive(Clone)]
struct Collector(UnboundedSender<ExportMetricsServiceRequest>);

#[tonic::async_trait]
impl MetricsService for Collector {
    async fn export(
        &self,
        request: Request<ExportMetricsServiceRequest>,
    ) -> Result<Response<ExportMetricsServiceResponse>, Status> {
        self.0.send(request.into_inner()).unwrap();
        Ok(Response::new(ExportMetricsServiceResponse::default()))
    }
}

struct FixtureService {
    child: Child,
    stderr: PathBuf,
}

impl FixtureService {
    fn start(data: &Path, model: SocketAddr, endpoint: &str) -> Self {
        Self::start_with_options(data, model, endpoint, |command| {
            command.args(["--model-streaming", "true"]);
        })
    }

    fn start_with_options(
        data: &Path,
        model: SocketAddr,
        endpoint: &str,
        configure: impl FnOnce(&mut Command),
    ) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_codeagent-server"));
        command
            .arg("--data-dir")
            .arg(data)
            .args([
                "--bind",
                "127.0.0.1:0",
                "--model-address",
                &model.to_string(),
                "--model",
                MODEL_MARKER,
            ])
            .env("CODEAGENT_BEARER_TOKEN", LAUNCHER)
            .env("CODEAGENT_OTLP_ENDPOINT", endpoint)
            .env_remove("CODEAGENT_OTLP_BEARER_TOKEN")
            .env_remove("CODEAGENT_OTLP_SAMPLE_PERCENT")
            .env_remove("CODEAGENT_MODEL_TOKEN")
            .env_remove("CODEAGENT_CHECKPOINT_SEAL_KEY")
            .stdin(Stdio::null())
            .stdout(Stdio::from(
                fs::File::create(data.join("child.stdout")).unwrap(),
            ))
            .stderr(Stdio::from(
                fs::File::create(data.join("child.stderr")).unwrap(),
            ));
        configure(&mut command);
        Self {
            child: command.spawn().unwrap(),
            stderr: data.join("child.stderr"),
        }
    }

    async fn address(&mut self, data: &Path) -> SocketAddr {
        timeout(DEADLINE, async {
            loop {
                assert!(
                    self.child.try_wait().unwrap().is_none(),
                    "服务提前退出：{}",
                    fs::read_to_string(data.join("child.stderr")).unwrap_or_default()
                );
                for line in fs::read_to_string(data.join("child.stdout"))
                    .unwrap_or_default()
                    .lines()
                {
                    if let Some(address) = line.strip_prefix("CodeAgent listening on http://") {
                        return address.parse().unwrap();
                    }
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap()
    }

    async fn wait(&mut self) {
        timeout(Duration::from_secs(15), async {
            loop {
                if let Some(status) = self.child.try_wait().unwrap() {
                    assert!(status.success(), "{status}");
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
    }
}

impl Drop for FixtureService {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if std::thread::panicking() {
            eprintln!(
                "服务端测试进程日志：{}",
                fs::read_to_string(&self.stderr).unwrap_or_default()
            );
        }
    }
}
