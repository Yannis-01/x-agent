//! 与一台语言服务器之间的连接：JSON-RPC 消息的读写、请求与响应的配对、
//! 服务器主动发来的消息的应答。
//!
//! 服务器通过标准输入输出通信，每条消息前面带有 `Content-Length` 头。读取放在
//! 独立的任务里，收到的响应按标识交还给等待的调用方；服务器发来的请求和通知
//! 由 [`Channel::serve`] 应答。

use std::collections::BTreeMap;
use std::pin::Pin;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};

/// 一次请求没有在期限内得到响应。
pub(crate) const TIMED_OUT: &str = "the language server did not answer in time";
/// 连接已经关闭，或者服务器没有正确启动。
pub(crate) const CLOSED: &str = "the language server connection is closed";
/// 单条消息的体量上限，用来防御异常的服务器输出。
const MAX_MESSAGE_BYTES: usize = 64 * 1024 * 1024;

/// 等待响应的请求。
type Pending = Arc<Mutex<BTreeMap<i64, oneshot::Sender<Result<Value, String>>>>>;

/// 服务器发来的消息。
enum Incoming {
    /// 服务器的请求：标识与方法。
    Request { id: Value, method: String },
    /// 服务器的通知：方法与参数。
    Notification { method: String, params: Value },
}

/// 连接的写入端。可以克隆，多个调用方共用同一个服务器输入。
#[derive(Clone)]
pub(crate) struct Channel {
    stdin: Arc<tokio::sync::Mutex<Pin<Box<dyn tokio::io::AsyncWrite + Send>>>>,
    next_id: Arc<AtomicI64>,
    pending: Pending,
}

impl Channel {
    /// 发送一条通知。连接已关闭时返回原因。
    pub(crate) async fn notify(&self, method: &str, params: Value) -> Result<(), String> {
        self.send(&json!({ "jsonrpc": "2.0", "method": method, "params": params }))
            .await
    }

    /// 发送一条请求并等待响应。超时、连接关闭和服务器返回错误都算失败。
    pub(crate) async fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (sender, receiver) = oneshot::channel();
        self.pending
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(id, sender);
        if let Err(error) = self
            .send(&json!({
                "jsonrpc": "2.0", "id": id, "method": method, "params": params
            }))
            .await
        {
            self.forget(id);
            return Err(error);
        }
        match tokio::time::timeout(timeout, receiver).await {
            Ok(Ok(answer)) => answer,
            Ok(Err(_)) => {
                self.forget(id);
                Err(CLOSED.to_owned())
            }
            Err(_) => {
                self.forget(id);
                Err(TIMED_OUT.to_owned())
            }
        }
    }

    /// 回复服务器发来的请求。
    pub(crate) async fn reply(&self, id: Value, result: Value) -> Result<(), String> {
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "result": result }))
            .await
    }

    /// 以错误回复服务器发来的请求。
    pub(crate) async fn reject(&self, id: Value, error: Value) -> Result<(), String> {
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "error": error }))
            .await
    }

    fn forget(&self, id: i64) {
        self.pending
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&id);
    }

    async fn send(&self, message: &Value) -> Result<(), String> {
        let body =
            serde_json::to_vec(message).map_err(|_| "the message cannot be encoded".to_owned())?;
        let mut stdin = self.stdin.lock().await;
        let written = async {
            stdin
                .write_all(format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes())
                .await?;
            stdin.write_all(&body).await?;
            stdin.flush().await
        }
        .await;
        written.map_err(|error| {
            if matches!(
                error.kind(),
                std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::UnexpectedEof
            ) {
                CLOSED.to_owned()
            } else {
                "the message cannot be sent to the language server".to_owned()
            }
        })
    }
}

/// 一条连接：写入端，加上读取任务的出口。
pub(crate) struct Connection {
    pub(crate) channel: Channel,
    incoming: mpsc::UnboundedReceiver<Incoming>,
    /// 读取任务结束时置位。
    closed: Arc<tokio::sync::Notify>,
}

impl Connection {
    /// 接管服务器的管道并开始读取。
    pub(crate) fn new(
        stdin: Pin<Box<dyn tokio::io::AsyncWrite + Send>>,
        stdout: Pin<Box<dyn tokio::io::AsyncRead + Send>>,
    ) -> Self {
        let (sender, incoming) = mpsc::unbounded_channel();
        let pending: Pending = Arc::default();
        let next_id = Arc::new(AtomicI64::new(1));
        let closed = Arc::new(tokio::sync::Notify::new());
        let reader = Reader {
            stdout: BufReader::new(stdout),
            sender,
            pending: Arc::clone(&pending),
        };
        let reader_closed = Arc::clone(&closed);
        tokio::spawn(async move {
            reader.run().await;
            reader_closed.notify_waiters();
        });
        Self {
            channel: Channel {
                stdin: Arc::new(tokio::sync::Mutex::new(stdin)),
                next_id,
                pending,
            },
            incoming,
            closed,
        }
    }

    /// 应答服务器发来的消息，直到连接关闭。
    ///
    /// 九种操作只会遇到下面这几种服务器请求，每种都给出固定的回复；其余请求按
    /// 不支持拒绝，服务器据此可以降级。通知在这里被丢弃：诊断暂存属于后续工作。
    pub(crate) async fn serve(mut self) {
        loop {
            let message = tokio::select! {
                message = self.incoming.recv() => match message {
                    Some(message) => message,
                    None => break,
                },
                () = self.closed.notified() => break,
            };
            let answer = match &message {
                Incoming::Request { method, .. } => match method.as_str() {
                    // 客户端没有声明支持工作区配置；部分服务器仍会询问，逐项回复空值。
                    "workspace/configuration" => {
                        let items = message.params().and_then(|params| params.get("items"));
                        let count = items.and_then(Value::as_array).map_or(1, Vec::len);
                        Reply::Result(Value::Array(vec![Value::Null; count]))
                    }
                    "client/registerCapability" | "window/workDoneProgress/create" => {
                        Reply::Result(Value::Null)
                    }
                    // 其余请求不实现，按无效请求回复。
                    _ => Reply::Error(json!({
                        "code": -32601, "message": "the client does not support this request"
                    })),
                },
                Incoming::Notification { .. } => continue,
            };
            let Incoming::Request { id, .. } = &message else {
                continue;
            };
            let sent = match &answer {
                Reply::Result(result) => self.channel.reply(id.clone(), result.clone()).await,
                Reply::Error(error) => self.channel.reject(id.clone(), error.clone()).await,
            };
            if let Err(error) = sent
                && error == CLOSED
            {
                break;
            }
        }
    }
}

/// 对服务器请求的应答：结果或者错误。
enum Reply {
    Result(Value),
    Error(Value),
}

impl Incoming {
    fn params(&self) -> Option<&Value> {
        match self {
            Self::Request { .. } => None,
            Self::Notification { params, .. } => Some(params),
        }
    }
}

/// 从服务器的标准输出读取消息。
struct Reader {
    stdout: BufReader<Pin<Box<dyn tokio::io::AsyncRead + Send>>>,
    sender: mpsc::UnboundedSender<Incoming>,
    pending: Pending,
}

impl Reader {
    async fn run(mut self) {
        loop {
            match self.read_message().await {
                Ok(Some(message)) => {
                    if self.dispatch(message).is_err() {
                        break;
                    }
                }
                _ => break,
            }
        }
        // 读取结束后，让所有等待中的请求以连接关闭结束。
        let waiting = std::mem::take(
            &mut *self
                .pending
                .lock()
                .unwrap_or_else(|error| error.into_inner()),
        );
        for (_, sender) in waiting {
            let _ = sender.send(Err(CLOSED.to_owned()));
        }
    }

    async fn read_message(&mut self) -> std::io::Result<Option<Value>> {
        let mut length: Option<usize> = None;
        loop {
            let mut line = String::new();
            if self.stdout.read_line(&mut line).await? == 0 {
                return Ok(None);
            }
            let line = line.trim_end();
            if line.is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':')
                && name.trim().eq_ignore_ascii_case("content-length")
                && let Ok(parsed) = value.trim().parse::<usize>()
            {
                length = Some(parsed);
            }
        }
        let length = length.ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, "missing content length")
        })?;
        if length > MAX_MESSAGE_BYTES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "message too large",
            ));
        }
        let mut body = vec![0; length];
        self.stdout.read_exact(&mut body).await?;
        serde_json::from_slice(&body)
            .map(Some)
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid body"))
    }

    /// 把一条消息交给等待方或应答任务。应答任务已经退出时返回错误。
    fn dispatch(&self, message: Value) -> Result<(), ()> {
        let object = message.as_object().ok_or(())?;
        let id = object.get("id").cloned();
        let method = object.get("method").and_then(Value::as_str);
        let incoming = match (id, method) {
            (Some(id), None) => {
                if let Some(request) = id.as_i64() {
                    let answer = match object.get("error") {
                        Some(error) => Err(describe_error(error)),
                        None => Ok(object.get("result").cloned().unwrap_or(Value::Null)),
                    };
                    if let Some(sender) = self
                        .pending
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .remove(&request)
                    {
                        let _ = sender.send(answer);
                    }
                }
                return Ok(());
            }
            (Some(id), Some(method)) => Incoming::Request {
                id,
                method: method.to_owned(),
            },
            (None, Some(method)) => Incoming::Notification {
                method: method.to_owned(),
                params: object.get("params").cloned().unwrap_or(Value::Null),
            },
            (None, None) => return Ok(()),
        };
        self.sender.send(incoming).map_err(|_| ())
    }
}

/// 把 JSON-RPC 的错误对象转成一句说明。
fn describe_error(error: &Value) -> String {
    let message = error
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("the language server reported an error");
    let code = error.get("code").and_then(Value::as_i64).unwrap_or(0);
    format!("{code}: {message}")
}

#[cfg(test)]
#[path = "../tests/unit/client.rs"]
mod tests;
