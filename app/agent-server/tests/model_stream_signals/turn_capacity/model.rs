//! 合成模型经真实回环 HTTP 提供流式响应，并用生命周期守卫计量在途请求。

use super::super::{
    DEADLINE,
    model::{FINISH, token_chunk},
};
use axum::{
    Json, Router,
    body::{Body, Bytes},
    http::Response,
    routing::post,
};
use futures_util::{StreamExt, stream::once};
use serde_json::Value;
use std::{
    convert::Infallible,
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::SeqCst},
    },
    time::Duration,
};
use tokio::{
    net::TcpListener,
    sync::{mpsc, watch},
    task::JoinHandle,
    time::{sleep, timeout},
};

pub(super) const SAMPLE: &str = "capacity fixture sample";
pub(super) const FIRST_TOKEN_DELAY: Duration = Duration::from_millis(25);
pub(super) const TAIL_DELAY: Duration = Duration::from_millis(100);

#[derive(Default)]
struct Requests {
    active: AtomicUsize,
    peak: AtomicUsize,
    total: AtomicUsize,
}

struct InFlight(Arc<Requests>);

impl InFlight {
    fn enter(requests: Arc<Requests>) -> Self {
        let active = requests.active.fetch_add(1, SeqCst) + 1;
        requests.peak.fetch_max(active, SeqCst);
        requests.total.fetch_add(1, SeqCst);
        Self(requests)
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, SeqCst);
    }
}

pub(super) struct Summary {
    pub active_requests: usize,
    pub max_active_requests: usize,
    pub total_requests: usize,
}

pub(super) struct SyntheticModel {
    pub address: SocketAddr,
    requests: Arc<Requests>,
    accepted: mpsc::UnboundedReceiver<()>,
    release: watch::Sender<bool>,
    server: JoinHandle<()>,
}

impl SyntheticModel {
    pub async fn start() -> Self {
        let requests = Arc::new(Requests::default());
        let counters = requests.clone();
        let (release, gate) = watch::channel(false);
        let (entered, accepted) = mpsc::unbounded_channel();
        let router = Router::new().route(
            "/v1/chat/completions",
            post(move |Json(input): Json<Value>| {
                let gate = gate.clone();
                let requests = counters.clone();
                let entered = entered.clone();
                async move {
                    assert_eq!(input["stream"], true);
                    assert_eq!(input["stream_options"]["include_usage"], true);
                    let active = InFlight::enter(requests);
                    let _ = entered.send(());
                    Response::builder()
                        .header("content-type", "text/event-stream")
                        .body(response_body(gate, active))
                        .unwrap()
                }
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self {
            address,
            requests,
            accepted,
            release,
            server,
        }
    }

    pub async fn wait_for_initial_requests(&mut self, expected: usize) {
        timeout(DEADLINE, async {
            for _ in 0..expected {
                self.accepted.recv().await.expect("合成模型已停止");
            }
        })
        .await
        .expect("合成模型未同时收到预期的初始请求");
    }

    pub fn allow_responses(&self) {
        self.release.send_replace(true);
    }

    pub fn summary(&self) -> Summary {
        Summary {
            active_requests: self.requests.active.load(SeqCst),
            max_active_requests: self.requests.peak.load(SeqCst),
            total_requests: self.requests.total.load(SeqCst),
        }
    }
}

fn response_body(mut gate: watch::Receiver<bool>, active: InFlight) -> Body {
    let first = once(async move {
        gate.wait_for(|ready| *ready).await.expect("容量波次被撤回");
        sleep(FIRST_TOKEN_DELAY).await;
        Ok::<Bytes, Infallible>(token_chunk(SAMPLE))
    });
    let tail = once(async move {
        sleep(TAIL_DELAY).await;
        // 最终块发布前结束模型计算。传输被取消时，流析构也会归还计数。
        drop(active);
        Ok::<Bytes, Infallible>(Bytes::from_static(FINISH.as_bytes()))
    });
    Body::from_stream(first.chain(tail))
}

impl Drop for SyntheticModel {
    fn drop(&mut self) {
        self.server.abort();
    }
}
