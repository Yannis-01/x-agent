//! 真实 HTTP 分块模型夹具，由测试控制每个模型片段的发送时点。

use super::DEADLINE;
use axum::{
    Json, Router,
    body::{Body, Bytes},
    http::Response,
    routing::post,
};
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::{
    io,
    net::SocketAddr,
    sync::{Arc, Mutex},
};
use tokio::{
    net::TcpListener,
    sync::{mpsc, oneshot},
    task::JoinHandle,
    time::timeout,
};
use tokio_stream::wrappers::ReceiverStream;

pub(super) const FINISH: &str = concat!(
    "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
    "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":7,\"completion_tokens\":3,\"total_tokens\":10}}\n\n",
    "data: [DONE]\n\n",
);

pub(super) fn token_chunk(text: &str) -> Bytes {
    let delta = json!({ "choices":[{"index":0,"delta":{"content":text,
        "reasoning_content":"只用于夹具的内部推理"},"finish_reason":null}] });
    Bytes::from(format!("data: {delta}\n\n"))
}

pub(super) struct Model {
    pub address: SocketAddr,
    body: Option<mpsc::Sender<Bytes>>,
    accepted: oneshot::Receiver<()>,
    server: JoinHandle<()>,
}

impl Model {
    pub async fn start() -> Self {
        let (body, reader) = mpsc::channel(4);
        let (request, accepted) = oneshot::channel();
        let pending = Arc::new(Mutex::new(Some((reader, request))));
        let router = Router::new().route(
            "/v1/chat/completions",
            post(move |Json(input): Json<Value>| {
                let pending = Arc::clone(&pending);
                async move {
                    assert_eq!(input["stream"], true);
                    assert_eq!(input["stream_options"]["include_usage"], true);
                    let (reader, request) =
                        pending.lock().unwrap().take().expect("只派发一个模型请求");
                    request.send(()).unwrap();
                    Response::builder()
                        .header("content-type", "text/event-stream")
                        .body(Body::from_stream(
                            ReceiverStream::new(reader).map(Ok::<Bytes, io::Error>),
                        ))
                        .unwrap()
                }
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self {
            address,
            body: Some(body),
            accepted,
            server,
        }
    }

    pub async fn entered(&mut self) {
        timeout(DEADLINE, &mut self.accepted)
            .await
            .unwrap()
            .unwrap();
    }

    pub async fn token(&self, text: &str) {
        self.send(token_chunk(text)).await;
    }

    pub async fn finish(&mut self) {
        self.send(FINISH).await;
        self.disconnect();
    }

    pub fn disconnect(&mut self) {
        drop(self.body.take());
    }

    async fn send(&self, text: impl Into<Bytes>) {
        self.body.as_ref().unwrap().send(text.into()).await.unwrap();
    }
}

impl Drop for Model {
    fn drop(&mut self) {
        self.server.abort();
    }
}
