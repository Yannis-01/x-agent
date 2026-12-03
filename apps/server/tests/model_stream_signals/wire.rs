//! 使用真实回环 HTTP/1.1 和 WebSocket 读取事件帧。

use super::DEADLINE;
use core_contracts::sse_event::parse_event_cursor;
use futures_util::StreamExt;
use serde_json::Value;
use std::net::SocketAddr;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpStream,
    time::timeout,
};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async,
    tungstenite::{Error, Message, client::IntoClientRequest},
};

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

pub(super) struct Frame {
    pub body: Value,
}

impl Frame {
    pub fn assert_token(
        &self,
        session: &str,
        turn: &str,
        text: &str,
        sequence: u64,
        index: u64,
        turn_version: u64,
    ) {
        assert_eq!(self.body["durability"], "transient", "{}", self.body);
        assert_eq!(self.body["event_type"], "Token");
        assert_eq!(self.body["event_version"], 1);
        assert_eq!(self.body["session_id"], session);
        assert_eq!(self.body["turn_id"], turn);
        assert_eq!(self.body["stream_sequence"], sequence);
        assert_eq!(
            self.body["payload"],
            serde_json::json!({
                "text":text,"token_index":index,"turn_state_version":turn_version,
            })
        );
        assert!(self.body.get("sequence").is_none());
        assert!(self.body.get("cursor").is_none());
    }
}

pub(super) struct SseFrame {
    body: Value,
    id: Option<String>,
    pub kind: String,
}

impl SseFrame {
    pub fn properties(&self) -> &Value {
        &self.body["properties"]
    }

    pub fn event_type(&self) -> Option<&str> {
        self.properties()["eventType"].as_str()
    }

    pub fn turn_id(&self) -> Option<&str> {
        self.properties()["turnID"].as_str()
    }

    pub fn session_id(&self) -> Option<&str> {
        self.properties()["sessionID"].as_str()
    }

    pub fn durable_id(&self) -> &str {
        let id = self.id.as_deref().expect("持久事件必须携带 SSE id");
        assert_eq!(self.body["id"], id);
        assert!(parse_event_cursor(id).is_some(), "无效的总线游标 {id}");
        id
    }

    pub fn assert_fact(&self, fact: &Value) {
        self.durable_id();
        assert_eq!(self.body["type"], self.kind);
        assert_eq!(self.body["sourceID"], fact["event_id"]);
        let source = self.body["sourceSequence"].as_str().unwrap();
        assert!(source.parse::<u64>().is_ok_and(|sequence| sequence > 0));
        for (property, field) in [
            ("eventID", "event_id"),
            ("sessionID", "session_id"),
            ("turnID", "turn_id"),
            ("eventType", "event_type"),
            ("eventVersion", "event_version"),
            ("sessionSequence", "sequence"),
            ("payloadDigest", "payload_digest"),
            ("occurredAt", "occurred_at"),
        ] {
            assert_eq!(self.properties()[property], fact[field], "字段 {property}");
        }
        let expected = fact["payload_json"]
            .as_str()
            .map_or(Value::Null, |payload| {
                serde_json::from_str(payload).unwrap()
            });
        assert_eq!(self.properties()["payload"], expected);
    }

    pub fn assert_token(
        &self,
        session: &str,
        turn: &str,
        text: &str,
        sequence: u64,
        index: u64,
        turn_version: u64,
    ) {
        assert_eq!(self.kind, "message.part.delta");
        assert_eq!(self.body["type"], self.kind);
        assert!(self.id.is_none(), "Token 不得发出 SSE id");
        assert!(self.body.get("sourceSequence").is_none());
        assert!(self.body.get("sourceID").is_none());
        let properties = self.properties();
        assert_eq!(properties["sessionID"], session);
        assert_eq!(properties["turnID"], turn);
        assert_eq!(properties["text"], text);
        assert_eq!(properties["streamSequence"], sequence);
        assert_eq!(properties["token_index"], index);
        assert_eq!(properties["turn_state_version"], turn_version);
        assert!(
            properties["attemptID"]
                .as_str()
                .is_some_and(|value| !value.is_empty())
        );
        assert!(properties.get("sessionSequence").is_none());
        assert!(properties.get("reasoning_content").is_none());
    }
}

pub(super) struct Cursor<'a> {
    session: &'a str,
    pub sequence: u64,
}

impl<'a> Cursor<'a> {
    pub fn new(session: &'a str, sequence: u64) -> Self {
        Self { session, sequence }
    }

    pub fn observe(&mut self, frame: &Frame) {
        self.observe_body(&frame.body);
    }

    pub fn observe_body(&mut self, body: &Value) {
        assert_eq!(body["durability"], "durable", "{body}");
        assert_eq!(body["session_id"], self.session);
        assert_ne!(body["event_type"], "Token");
        assert!(body.get("stream_sequence").is_none());
        self.sequence += 1;
        assert_eq!(body["sequence"], self.sequence);
        assert_eq!(
            body["cursor"],
            format!("{}:{}", self.session, self.sequence)
        );
    }
}

pub(super) struct Sse {
    reader: BufReader<TcpStream>,
    pending: Vec<u8>,
    session: String,
}

impl Sse {
    pub async fn status(addr: SocketAddr, session: &str, secret: &str) -> u16 {
        let (_, head) = Self::connect(addr, session, secret, None).await;
        status(&head)
    }

    pub async fn open(
        addr: SocketAddr,
        session: &str,
        secret: &str,
        last_event: Option<&str>,
    ) -> Self {
        let (reader, head) = Self::connect(addr, session, secret, last_event).await;
        assert_eq!(status(&head), 200, "{head}");
        let lower = head.to_ascii_lowercase();
        assert!(lower.contains("content-type: text/event-stream"));
        assert!(lower.contains("transfer-encoding: chunked"));
        assert!(lower.contains("cache-control: no-cache, no-transform"));
        let mut stream = Self {
            reader,
            pending: Vec::new(),
            session: session.to_owned(),
        };
        let connected = stream.next().await;
        assert_eq!(connected.kind, "server.connected");
        assert!(connected.id.is_none());
        assert!(
            connected.body["epoch"]
                .as_str()
                .is_some_and(|epoch| epoch.len() == 32)
        );
        stream
    }

    async fn connect(
        addr: SocketAddr,
        session: &str,
        secret: &str,
        last_event: Option<&str>,
    ) -> (BufReader<TcpStream>, String) {
        timeout(DEADLINE, async {
            let mut socket = TcpStream::connect(addr).await.unwrap();
            let last = last_event.map_or_else(String::new, |id| format!("Last-Event-ID: {id}\r\n"));
            let path = format!("/api/v1/event?session_id={session}");
            socket.write_all(format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nAuthorization: Bearer {secret}\r\n{last}\r\n").as_bytes()).await.unwrap();
            let mut reader = BufReader::new(socket);
            let mut header = String::new();
            loop {
                let mut line = String::new();
                assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
                if line == "\r\n" { break; }
                header.push_str(&line);
            }
            (reader, header)
        }).await.expect("等待 SSE 响应头超时")
    }

    pub async fn next(&mut self) -> SseFrame {
        timeout(DEADLINE, self.read_event())
            .await
            .expect("等待 SSE 事件超时")
    }

    /// 实例总线同目录的持久事实由消费者按会话分流。
    pub async fn next_for_session(&mut self) -> SseFrame {
        timeout(DEADLINE, async {
            loop {
                let frame = self.read_event().await;
                assert_ne!(frame.kind, "server.replay_truncated", "{}", frame.body);
                if frame.session_id() == Some(self.session.as_str()) {
                    return frame;
                }
            }
        })
        .await
        .expect("等待当前会话的 SSE 事件超时")
    }

    async fn read_event(&mut self) -> SseFrame {
        loop {
            if let Some(end) = self.pending.windows(2).position(|pair| pair == b"\n\n") {
                let frame: Vec<u8> = self.pending.drain(..end + 2).collect();
                let frame = std::str::from_utf8(&frame).unwrap();
                if let Some(data) = frame.lines().find_map(|line| line.strip_prefix("data: ")) {
                    let id = frame
                        .lines()
                        .find_map(|line| line.strip_prefix("id:"))
                        .map(str::trim)
                        .map(str::to_owned);
                    let kind = frame
                        .lines()
                        .find_map(|line| line.strip_prefix("event:"))
                        .map(str::trim)
                        .map(str::to_owned)
                        .expect("SSE 事件必须声明类型");
                    return SseFrame {
                        body: serde_json::from_str(data).unwrap(),
                        id,
                        kind,
                    };
                }
                continue;
            }
            let mut chunk = String::new();
            assert_ne!(
                self.reader.read_line(&mut chunk).await.unwrap(),
                0,
                "SSE 连接提前结束"
            );
            let length = usize::from_str_radix(chunk.trim(), 16).unwrap();
            assert!(
                (1..=64 * 1024).contains(&length),
                "无效的 SSE HTTP 块长度 {length}"
            );
            let mut payload = vec![0; length];
            self.reader.read_exact(&mut payload).await.unwrap();
            let mut end = [0; 2];
            self.reader.read_exact(&mut end).await.unwrap();
            assert_eq!(&end, b"\r\n");
            self.pending.extend(payload);
        }
    }
}

pub(super) async fn ws_handshake(
    addr: SocketAddr,
    session: &str,
    secret: &str,
    after: u64,
) -> Result<Socket, Error> {
    let mut request =
        format!("ws://{addr}/api/v1/sessions/{session}/events/ws?cursor={session}:{after}")
            .into_client_request()
            .unwrap();
    request
        .headers_mut()
        .insert("authorization", format!("Bearer {secret}").parse().unwrap());
    timeout(DEADLINE, connect_async(request))
        .await
        .unwrap()
        .map(|(socket, _)| socket)
}

pub(super) async fn ws(addr: SocketAddr, session: &str, secret: &str, after: u64) -> Socket {
    ws_handshake(addr, session, secret, after).await.unwrap()
}

pub(super) async fn ws_frame(socket: &mut Socket) -> Frame {
    timeout(DEADLINE, async {
        loop {
            match socket.next().await.unwrap().unwrap() {
                Message::Text(text) => {
                    return Frame {
                        body: serde_json::from_str(&text).unwrap(),
                    };
                }
                Message::Pong(_) | Message::Ping(_) => continue,
                unexpected => panic!("WebSocket 提前结束 {unexpected:?}"),
            }
        }
    })
    .await
    .expect("等待 WebSocket 事件超时")
}

pub(super) async fn post(
    addr: SocketAddr,
    path: &str,
    token: &str,
    body: Value,
    expected: u16,
) -> Value {
    post_with_headers(addr, path, token, body, expected, &[]).await
}

pub(super) async fn post_with_headers(
    addr: SocketAddr,
    path: &str,
    token: &str,
    body: Value,
    expected: u16,
    headers: &[(&str, &str)],
) -> Value {
    request(
        addr,
        "POST",
        path,
        token,
        &body.to_string(),
        expected,
        headers,
    )
    .await
}

pub(super) async fn get_json(addr: SocketAddr, path: &str, token: &str) -> Value {
    request(addr, "GET", path, token, "", 200, &[]).await
}

async fn request(
    addr: SocketAddr,
    method: &str,
    path: &str,
    token: &str,
    body: &str,
    expected: u16,
    headers: &[(&str, &str)],
) -> Value {
    timeout(DEADLINE, async {
        let mut socket = TcpStream::connect(addr).await.unwrap();
        let headers: String = headers
            .iter()
            .map(|(name, value)| format!("{name}: {value}\r\n"))
            .collect();
        socket.write_all(format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nAuthorization: Bearer {token}\r\n{headers}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
        let mut reply = String::new();
        socket.read_to_string(&mut reply).await.unwrap();
        let (head, data) = reply.split_once("\r\n\r\n").unwrap();
        assert_eq!(status(head), expected, "{reply}");
        serde_json::from_str(data).unwrap()
    }).await.expect("等待本机 HTTP 请求完成超时")
}

fn status(head: &str) -> u16 {
    head.split_whitespace().nth(1).unwrap().parse().unwrap()
}
