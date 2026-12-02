//! 三种观测数据共用部署者选定的 OTLP gRPC 通道。

use super::{TrafficGate, config::Configuration};
use opentelemetry::trace::TracerProvider;
use opentelemetry_otlp::WithTonicConfig;
use opentelemetry_sdk::{
    Resource,
    logs::SdkLoggerProvider,
    metrics::{PeriodicReader, SdkMeterProvider},
    trace::{Sampler, SdkTracer, SdkTracerProvider},
};
use std::{sync::Arc, time::Duration};
use tonic::{
    Status,
    transport::{ClientTlsConfig, Endpoint},
};

const IO_TIMEOUT: Duration = Duration::from_secs(2);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);

pub(super) struct Providers {
    pub(super) trace: SdkTracerProvider,
    pub(super) logs: SdkLoggerProvider,
    pub(super) metrics: SdkMeterProvider,
}

impl Providers {
    pub(super) fn new(config: Configuration, traffic: Arc<TrafficGate>) -> Option<Self> {
        let tls = config.endpoint.scheme_str() == Some("https");
        let mut endpoint = Endpoint::from(config.endpoint)
            .connect_timeout(IO_TIMEOUT)
            .timeout(IO_TIMEOUT);
        if tls {
            endpoint = endpoint
                .tls_config(ClientTlsConfig::new().with_native_roots())
                .ok()?;
        }
        let channel = endpoint.connect_lazy();
        let metadata = move || {
            let authorization = config.authorization.clone();
            let traffic = traffic.clone();
            move |mut request: tonic::Request<()>| -> Result<tonic::Request<()>, Status> {
                if traffic.disabled() {
                    return Err(Status::cancelled("telemetry export disabled"));
                }
                // 清空 OTLP SDK 可能合入的环境请求头，仅使用 CodeAgent 的部署配置。
                request.metadata_mut().clear();
                if let Some(value) = &authorization {
                    request
                        .metadata_mut()
                        .insert("authorization", value.clone());
                }
                Ok(request)
            }
        };
        let trace = opentelemetry_otlp::SpanExporter::builder()
            .with_tonic()
            .with_channel(channel.clone())
            .with_interceptor(metadata())
            .build()
            .ok()?;
        let logs = opentelemetry_otlp::LogExporter::builder()
            .with_tonic()
            .with_channel(channel.clone())
            .with_interceptor(metadata())
            .build()
            .ok()?;
        let metrics = opentelemetry_otlp::MetricExporter::builder()
            .with_tonic()
            .with_channel(channel)
            .with_interceptor(metadata())
            .build()
            .ok()?;
        // 使用固定资源属性，避免宿主名、用户目录或通用 OTEL_RESOURCE_ATTRIBUTES 意外外发。
        let resource = Resource::builder_empty()
            .with_service_name("CodeAgent")
            .build();
        Some(Self {
            trace: SdkTracerProvider::builder()
                .with_batch_exporter(trace)
                .with_sampler(Sampler::TraceIdRatioBased(config.sampling_ratio))
                .with_resource(resource.clone())
                .build(),
            logs: SdkLoggerProvider::builder()
                .with_batch_exporter(logs)
                .with_resource(resource.clone())
                .build(),
            metrics: SdkMeterProvider::builder()
                .with_reader(
                    PeriodicReader::builder(metrics)
                        .with_interval(Duration::from_secs(30))
                        .build(),
                )
                .with_resource(resource)
                .build(),
        })
    }

    pub(super) fn tracer(&self) -> SdkTracer {
        self.trace.tracer("codeagent")
    }

    pub(super) fn shutdown(self) {
        // 导出故障不应阻止本机服务退出。各 Provider 的刷新有独立上限。
        let _ = self.trace.shutdown_with_timeout(SHUTDOWN_TIMEOUT);
        let _ = self.logs.shutdown_with_timeout(SHUTDOWN_TIMEOUT);
        // SDK 周期 Reader 会以自己的五秒上限等待最后一批指标。
        let _ = self.metrics.shutdown();
    }
}
