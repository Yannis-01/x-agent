use super::{
    super::{
        LOCAL_SECURITY_TARGET, LOCAL_WASI_DEPENDENCY_TARGET, LOCAL_WORKER_DEPENDENCY_TARGET,
        TARGET,
        component::{Component, component_span},
        providers::Providers,
        subscriber, trace_id, turn_span,
    },
    *,
};
use opentelemetry::metrics::MeterProvider;
use opentelemetry_proto::tonic::collector::{
    logs::v1::{
        ExportLogsServiceRequest, ExportLogsServiceResponse,
        logs_service_server::{LogsService, LogsServiceServer},
    },
    metrics::v1::{
        ExportMetricsServiceRequest, ExportMetricsServiceResponse,
        metrics_service_server::{MetricsService, MetricsServiceServer},
    },
    trace::v1::{
        ExportTraceServiceRequest, ExportTraceServiceResponse,
        trace_service_server::{TraceService, TraceServiceServer},
    },
};
use tokio::sync::mpsc::{self, UnboundedSender};
use tokio_stream::wrappers::TcpListenerStream;
use tonic::{Request, Response, Status, transport::Server};

#[derive(Clone)]
struct Collector(UnboundedSender<&'static str>);

#[tonic::async_trait]
impl TraceService for Collector {
    async fn export(
        &self,
        request: Request<ExportTraceServiceRequest>,
    ) -> Result<Response<ExportTraceServiceResponse>, Status> {
        assert!(request.metadata().get("authorization").is_none());
        let spans = request
            .get_ref()
            .resource_spans
            .iter()
            .flat_map(|resource| &resource.scope_spans)
            .flat_map(|scope| &scope.spans)
            .collect::<Vec<_>>();
        assert_eq!(spans.len(), 3);
        let http = spans
            .iter()
            .find(|span| span.name == "http.request")
            .unwrap();
        let turn = spans.iter().find(|span| span.name == "turn.run").unwrap();
        let component = spans
            .iter()
            .find(|span| span.name == "component.call")
            .unwrap();
        assert_eq!(component.trace_id, turn.trace_id);
        assert_eq!(component.parent_span_id, turn.span_id);
        assert_ne!(http.trace_id, turn.trace_id);
        assert!(
            http.attributes
                .iter()
                .any(|value| value.key == "status_code")
        );
        assert!(
            spans
                .iter()
                .flat_map(|span| &span.attributes)
                .all(|value| value.key != "code.file.path")
        );
        self.0.send("trace").unwrap();
        Ok(Response::new(ExportTraceServiceResponse::default()))
    }
}

#[tonic::async_trait]
impl LogsService for Collector {
    async fn export(
        &self,
        request: Request<ExportLogsServiceRequest>,
    ) -> Result<Response<ExportLogsServiceResponse>, Status> {
        let logs = request
            .get_ref()
            .resource_logs
            .iter()
            .flat_map(|resource| &resource.scope_logs)
            .flat_map(|scope| &scope.log_records)
            .collect::<Vec<_>>();
        assert_eq!(logs.len(), 1);
        assert!(
            logs[0]
                .attributes
                .iter()
                .any(|value| value.key == "status_code")
        );
        assert!(!format!("{:?}", logs[0]).contains("sensitive-marker"));
        self.0.send("log").unwrap();
        Ok(Response::new(ExportLogsServiceResponse::default()))
    }
}

#[tonic::async_trait]
impl MetricsService for Collector {
    async fn export(
        &self,
        request: Request<ExportMetricsServiceRequest>,
    ) -> Result<Response<ExportMetricsServiceResponse>, Status> {
        assert!(!request.get_ref().resource_metrics.is_empty());
        self.0.send("metric").unwrap();
        Ok(Response::new(ExportMetricsServiceResponse::default()))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn explicit_opt_in_exports_three_signals_to_loopback_collector() {
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let (sent, mut records) = mpsc::unbounded_channel();
    let collector = Collector(sent);
    let server = tokio::spawn(
        Server::builder()
            .add_service(TraceServiceServer::new(collector.clone()))
            .add_service(LogsServiceServer::new(collector.clone()))
            .add_service(MetricsServiceServer::new(collector))
            .serve_with_incoming(TcpListenerStream::new(listener)),
    );
    let providers = configure(variables(&[(ENDPOINT, &endpoint)]), Providers::new)
        .unwrap()
        .unwrap()
        .unwrap();
    tracing::subscriber::with_default(
        subscriber(
            Some(&providers),
            std::io::sink,
            std::io::sink,
            std::io::sink,
            std::io::sink,
            std::io::sink,
            std::io::sink,
        ),
        || {
            tracing::warn!(detail = "sensitive-marker", "untrusted_detail");
            tracing::error!(target: LOCAL_SECURITY_TARGET, severity = "P0", "fixture emergency");
            tracing::warn!(
                target: LOCAL_WORKER_DEPENDENCY_TARGET,
                missing_optional_services = 1,
                "worker_optional_dependencies_degraded"
            );
            tracing::warn!(
                target: LOCAL_WASI_DEPENDENCY_TARGET,
                parent: None,
                missing_optional_services = 2,
                "wasi_optional_dependencies_degraded"
            );
            let request = tracing::info_span!(target: TARGET, "http.request", status_code = 500);
            request.in_scope(|| {
                tracing::warn!(target: codeagent_plugin_http_server::LOG_TARGET, status_code = 500, "http_request_failed");
                let turn = turn_span(false);
                let expected = trace_id(&turn).unwrap();
                turn.in_scope(|| {
                    let component = component_span(Component::WorkerTool);
                    assert_eq!(trace_id(&component).as_deref(), Some(expected.as_str()));
                });
            });
        },
    );
    let counter = providers
        .metrics
        .meter("codeagent")
        .u64_counter("test.requests")
        .build();
    counter.add(1, &[]);
    tokio::task::spawn_blocking(move || providers.shutdown())
        .await
        .unwrap();
    let mut actual = std::collections::BTreeSet::new();
    while actual.len() < 3 {
        let signal = tokio::time::timeout(std::time::Duration::from_secs(3), records.recv())
            .await
            .unwrap()
            .unwrap();
        actual.insert(signal);
    }
    assert_eq!(actual, ["log", "metric", "trace"].into_iter().collect());
    server.abort();
}
