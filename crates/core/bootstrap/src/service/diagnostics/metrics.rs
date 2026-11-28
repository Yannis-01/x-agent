//! 聚合 HTTP 结果和资源耗时，与遥测采样开关无关。

use axum::{
    extract::{Request, State},
    middleware::Next,
    response::Response,
};
use serde::Serialize;
use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
    time::Instant,
};

#[derive(Clone)]
pub(in crate::service) struct Metrics(Arc<Counters>);

struct Counters {
    started: Instant,
    completed: AtomicU64,
    client_errors: AtomicU64,
    server_errors: AtomicU64,
    http_elapsed_micros: AtomicU64,
}

#[derive(Serialize)]
pub(super) struct Report {
    uptime_seconds: u64,
    http_completed: u64,
    http_client_errors: u64,
    http_server_errors: u64,
    http_elapsed_micros: u64,
}

impl Metrics {
    pub(in crate::service) fn new() -> Self {
        Self(Arc::new(Counters {
            started: Instant::now(),
            completed: AtomicU64::new(0),
            client_errors: AtomicU64::new(0),
            server_errors: AtomicU64::new(0),
            http_elapsed_micros: AtomicU64::new(0),
        }))
    }

    pub(super) fn snapshot(&self) -> Report {
        Report {
            uptime_seconds: self.0.started.elapsed().as_secs(),
            http_completed: self.0.completed.load(Relaxed),
            http_client_errors: self.0.client_errors.load(Relaxed),
            http_server_errors: self.0.server_errors.load(Relaxed),
            http_elapsed_micros: self.0.http_elapsed_micros.load(Relaxed),
        }
    }
}

pub(in crate::service) async fn observe(
    State(metrics): State<Metrics>,
    request: Request,
    next: Next,
) -> Response {
    let started = Instant::now();
    // 不读取请求路径、Trace ID、正文、Header 或错误文本。
    let response = next.run(request).await;
    if response.status().is_client_error() {
        metrics.0.client_errors.fetch_add(1, Relaxed);
    } else if response.status().is_server_error() {
        metrics.0.server_errors.fetch_add(1, Relaxed);
    }
    metrics.0.http_elapsed_micros.fetch_add(
        u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX),
        Relaxed,
    );
    metrics.0.completed.fetch_add(1, Relaxed);
    response
}
