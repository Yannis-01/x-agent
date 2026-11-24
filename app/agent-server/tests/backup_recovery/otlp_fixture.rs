//! 使用实际服务二进制和独立回环 OTLP 收集器验证生产指标。

use super::*;
use opentelemetry_proto::tonic::collector::metrics::v1::{
    ExportMetricsServiceRequest, ExportMetricsServiceResponse,
    metrics_service_server::{MetricsService, MetricsServiceServer},
};
use std::{
    path::Path,
    process::{Child, Command, Stdio},
};
use tokio::{sync::mpsc, task::JoinHandle};
use tokio_stream::wrappers::TcpListenerStream;
use tonic::{Request, Response, Status, transport::Server};

const LIMIT: Duration = Duration::from_secs(15);

#[derive(Clone)]
struct Collector(mpsc::UnboundedSender<ExportMetricsServiceRequest>);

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

pub(super) struct MetricsFixture {
    child: Child,
    collector: JoinHandle<Result<(), tonic::transport::Error>>,
    reports: mpsc::UnboundedReceiver<ExportMetricsServiceRequest>,
}

impl MetricsFixture {
    pub(super) async fn start(data: &Path, profile: Option<&Path>) -> (SocketAddr, Self) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let (send, reports) = mpsc::unbounded_channel();
        let collector = tokio::spawn(
            Server::builder()
                .add_service(MetricsServiceServer::new(Collector(send)))
                .serve_with_incoming(TcpListenerStream::new(listener)),
        );
        let mut command = Command::new(env!("CARGO_BIN_EXE_codeagent-server"));
        command
            .arg("--data-dir")
            .arg(data)
            .args(["--bind", "127.0.0.1:0"]);
        if let Some(profile) = profile {
            command.arg("--profile").arg(profile);
        }
        let child = command
            .env("CODEAGENT_BEARER_TOKEN", TOKEN)
            .env("CODEAGENT_OTLP_ENDPOINT", endpoint)
            .env_remove("CODEAGENT_OTLP_BEARER_TOKEN")
            .env_remove("CODEAGENT_OTLP_SAMPLE_PERCENT")
            .env_remove("CODEAGENT_CHECKPOINT_SEAL_KEY")
            .stdin(Stdio::null())
            .stdout(Stdio::from(
                fs::File::create(data.join("child.stdout")).unwrap(),
            ))
            .stderr(Stdio::from(
                fs::File::create(data.join("child.stderr")).unwrap(),
            ))
            .spawn()
            .unwrap();
        let mut fixture = Self {
            child,
            collector,
            reports,
        };
        let address = fixture.address(data).await;
        (address, fixture)
    }

    async fn address(&mut self, data: &Path) -> SocketAddr {
        timeout(LIMIT, async {
            loop {
                assert!(
                    self.child.try_wait().unwrap().is_none(),
                    "服务提前退出：{}",
                    fs::read_to_string(data.join("child.stderr")).unwrap_or_default()
                );
                if let Some(address) = fs::read_to_string(data.join("child.stdout"))
                    .unwrap_or_default()
                    .lines()
                    .filter_map(|line| line.strip_prefix("CodeAgent listening on http://"))
                    .find_map(|address| address.parse().ok())
                {
                    return address;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap()
    }

    pub(super) async fn finish(mut self, address: SocketAddr) -> ExportMetricsServiceRequest {
        let stopped = request(
            address,
            "POST",
            "/api/v1/status/stop",
            r#"{"confirm":true}"#,
        )
        .await;
        assert!(stopped.starts_with("HTTP/1.1 202"), "{stopped}");
        timeout(LIMIT, async {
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
        let mut export = timeout(LIMIT, self.reports.recv()).await.unwrap().unwrap();
        while let Ok(batch) = self.reports.try_recv() {
            export = batch;
        }
        export
    }
}

impl Drop for MetricsFixture {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.collector.abort();
    }
}
