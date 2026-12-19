//! 只读取真实 HTTP 响应和 SSE 帧，不向总线手工注入事件。
use super::{LIMIT, SocketAddr, Value, timeout};
use axum::{
    body::{Body, to_bytes},
    http::{HeaderMap, Request},
};
use http_body_util::BodyExt;
use hyper::body::Incoming;
use hyper_util::{client::legacy::Client, rt::TokioExecutor};

pub(super) const AUTH: &str = "queue-v2-test";

/// 在独立回环端口发送一次请求；由 HTTP 库解码分块传输。
async fn open(
    addr: SocketAddr,
    method: &str,
    path: &str,
    body: Value,
    code: u16,
    header: Option<(&str, &str)>,
) -> (HeaderMap, Incoming) {
    let mut builder = Request::builder();
    if let Some((name, value)) = header {
        builder = builder.header(name, value);
    }
    let req = builder
        .method(method)
        .uri(format!("http://{addr}{path}"))
        .header("authorization", format!("Bearer {AUTH}"))
        .header("content-type", "application/json")
        .header(
            "accept",
            if path.starts_with("/api/v2/event?") {
                "text/event-stream"
            } else {
                "application/json"
            },
        )
        .body(if body.is_null() {
            Body::empty()
        } else {
            Body::from(body.to_string())
        })
        .unwrap();
    let client = Client::builder(TokioExecutor::new()).build_http::<Body>();
    let response = timeout(LIMIT, client.request(req))
        .await
        .expect("HTTP deadline")
        .unwrap();
    let status = response.status().as_u16();
    if status != code {
        let error = to_bytes(Body::new(response.into_body()), 8192)
            .await
            .unwrap();
        panic!(
            "{method} {path} expected {code}, got {status}: {}",
            String::from_utf8_lossy(&error)
        );
    }
    let (parts, stream) = response.into_parts();
    (parts.headers, stream)
}

/// 解码普通 JSON 回执。
pub(super) async fn send(
    addr: SocketAddr,
    method: &str,
    path: &str,
    body: Value,
    code: u16,
) -> Value {
    exchange(addr, method, path, body, code, None).await.1
}

/// 在 status 和 abort 路径核对真实 Run 请求头与响应头。
pub(super) async fn exchange(
    addr: SocketAddr,
    method: &str,
    path: &str,
    body: Value,
    code: u16,
    header: Option<(&str, &str)>,
) -> (HeaderMap, Value) {
    let (headers, stream) = open(addr, method, path, body, code, header).await;
    let bytes = timeout(LIMIT, to_bytes(Body::new(stream), 1024 * 1024))
        .await
        .unwrap()
        .unwrap();
    let response: Value = serde_json::from_slice(&bytes).unwrap();
    eprintln!("{method} {path} => {code} {response}");
    (headers, response)
}

/// 按 SSE 空行分帧，保留同一网络块中的后续事件。
pub(super) struct Events {
    /// 已订阅的工作区事件流。
    stream: Incoming,
    /// 还没被消费的原始字节。
    buffer: Vec<u8>,
    /// 已观察到的状态，用于核实每次 Run 成对进入和退出 Busy。
    states: Vec<String>,
}

impl Events {
    /// 在发起业务请求之前等待订阅成功。
    pub(super) async fn open(addr: SocketAddr, workspace: &str) -> Self {
        let (_, stream) = open(
            addr,
            "GET",
            &format!("/api/v2/event?workspace={workspace}"),
            Value::Null,
            200,
            None,
        )
        .await;
        Self {
            stream,
            buffer: Vec::new(),
            states: Vec::new(),
        }
    }

    /// 支持 LF 和 CRLF 分隔，不假设网络帧与事件一一对应。
    async fn frame(&mut self) -> (String, Value) {
        let mut event = String::new();
        let mut data = Vec::new();
        loop {
            while let Some(end) = self.buffer.iter().position(|&b| b == b'\n') {
                let line: Vec<_> = self.buffer.drain(..=end).collect();
                let line = std::str::from_utf8(&line)
                    .unwrap()
                    .trim_end_matches(['\r', '\n']);
                if line.is_empty() {
                    if !data.is_empty() {
                        return (event, serde_json::from_str(&data.join("\n")).unwrap());
                    }
                    event.clear();
                } else if let Some(name) = line.strip_prefix("event:") {
                    event = name.trim().to_owned();
                } else if let Some(value) = line.strip_prefix("data:") {
                    data.push(value.trim_start().to_owned());
                }
            }
            let frame = self.stream.frame().await.expect("SSE closed").unwrap();
            if let Some(bytes) = frame.data_ref() {
                self.buffer.extend_from_slice(bytes);
            }
        }
    }

    /// 严格比较下一帧队列事实，记录同一流上的状态变化供诊断。
    pub(super) async fn next(&mut self, sid: &str, expected: &str) -> Value {
        timeout(LIMIT, async {
            loop {
                let (kind, event) = self.frame().await;
                let fields = &event["properties"];
                if kind == "session.error" && expected != kind {
                    panic!("unexpected SSE failure: {fields}");
                }
                if kind == "session.status" {
                    assert_eq!(fields["sessionID"], sid);
                    self.states
                        .push(fields["status"]["type"].as_str().unwrap().to_owned());
                }
                if kind.starts_with("session.queued_command_")
                    || kind.starts_with("session.next.compaction.")
                    || kind == "session.compacted"
                    || kind == expected
                {
                    eprintln!("SSE {kind} {fields}");
                    assert_eq!(fields["sessionID"], sid);
                    assert_eq!(event["type"], kind);
                    assert_eq!(kind, expected);
                    return fields.clone();
                }
                if kind == "session.status" {
                    eprintln!("SSE {kind} {fields}");
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("missing {expected}"))
    }

    /// 等最后一轮安全回到 Idle，同时检查没有额外消费或漏掉状态切换。
    pub(super) async fn idle(&mut self, sid: &str, runs: usize) {
        self.statuses(sid, &["busy", "idle"].repeat(runs)).await;
    }

    /// 只接受指定的状态迁移序列，已收到的状态同样参与比对。
    pub(super) async fn statuses(&mut self, sid: &str, expected: &[&str]) {
        while self.states.len() < expected.len() {
            self.next(sid, "session.status").await;
        }
        assert_eq!(self.states, expected);
    }
}
