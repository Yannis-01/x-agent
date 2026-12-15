//! 连接层的协议读写：消息的封包与解包、请求与响应的配对、连接关闭和超时。

use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

use super::{CLOSED, Connection, TIMED_OUT};

/// 测试持有的服务器端：读宿主写出的消息，写服务器的应答。
struct Harness {
    /// 宿主写给服务器的字节从这里读出。
    to_server: BufReader<tokio::io::DuplexStream>,
    /// 服务器向宿主写入消息。
    to_client: tokio::io::DuplexStream,
}

impl Harness {
    /// 建立一条内存连接，返回宿主端的连接和服务器端。
    fn new() -> (Connection, Self) {
        let (client_to_server, to_server) = tokio::io::duplex(64);
        let (to_client, client_reads) = tokio::io::duplex(64);
        (
            Connection::new(Box::pin(client_to_server), Box::pin(client_reads)),
            Self {
                to_server: BufReader::new(to_server),
                to_client,
            },
        )
    }

    /// 服务器写出一条 framed 消息。
    async fn send(&mut self, message: &Value) {
        let body = serde_json::to_vec(message).expect("a JSON body");
        self.to_client
            .write_all(format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes())
            .await
            .expect("the pipe is open");
        self.to_client
            .write_all(&body)
            .await
            .expect("the pipe is open");
    }

    /// 读出宿主写给服务器的下一条消息。
    async fn next(&mut self) -> Value {
        let mut length = None;
        loop {
            let mut line = String::new();
            self.to_server
                .read_line(&mut line)
                .await
                .expect("the pipe is open");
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
        let mut body = vec![0; length.expect("a content length")];
        self.to_server
            .read_exact(&mut body)
            .await
            .expect("the pipe is open");
        serde_json::from_slice(&body).expect("a JSON body")
    }
}

#[tokio::test]
async fn a_request_is_framed_and_paired_with_its_response() {
    let (connection, mut h) = Harness::new();
    let channel = connection.channel;
    let asking = tokio::spawn(async move {
        channel
            .request("a/b", json!({ "n": 1 }), Duration::from_secs(5))
            .await
    });
    let request = h.next().await;
    assert_eq!(request["method"], "a/b");
    assert_eq!(request["params"]["n"], 1);
    let id = request["id"].clone();
    h.send(&json!({ "jsonrpc": "2.0", "id": id, "result": { "ok": true } }))
        .await;
    assert_eq!(asking.await.unwrap().unwrap(), json!({ "ok": true }));
}

#[tokio::test]
async fn an_error_response_and_a_closed_connection_are_told_apart() {
    let (connection, mut h) = Harness::new();
    let channel = connection.channel;
    let asking = tokio::spawn({
        let channel = channel.clone();
        async move {
            channel
                .request("a/b", json!(null), Duration::from_secs(5))
                .await
        }
    });
    let request = h.next().await;
    h.send(&json!({
        "jsonrpc": "2.0", "id": request["id"],
        "error": { "code": -32602, "message": "bad params" }
    }))
    .await;
    assert_eq!(asking.await.unwrap(), Err("-32602: bad params".to_owned()));

    let asking = tokio::spawn(async move {
        channel
            .request("a/b", json!(null), Duration::from_secs(5))
            .await
    });
    let _request = h.next().await;
    drop(h);
    assert_eq!(asking.await.unwrap(), Err(CLOSED.to_owned()));
}

#[tokio::test]
async fn an_unanswered_request_times_out() {
    let (connection, mut h) = Harness::new();
    let channel = connection.channel;
    let outcome = tokio::spawn(async move {
        channel
            .request("a/b", json!(null), Duration::from_millis(20))
            .await
    });
    let _request = h.next().await;
    assert_eq!(outcome.await.unwrap(), Err(TIMED_OUT.to_owned()));
}

#[tokio::test]
async fn server_requests_are_answered_until_the_connection_closes() {
    let (connection, mut h) = Harness::new();
    let serving = tokio::spawn(connection.serve());
    h.send(&json!({
        "jsonrpc": "2.0", "id": "progress",
        "method": "window/workDoneProgress/create", "params": { "token": "t" }
    }))
    .await;
    let reply = h.next().await;
    assert_eq!(reply["id"], "progress");
    assert_eq!(reply["result"], json!(null));

    h.send(&json!({
        "jsonrpc": "2.0", "id": 7, "method": "unsupported/request", "params": null
    }))
    .await;
    let reply = h.next().await;
    assert_eq!(reply["id"], 7);
    assert_eq!(reply["error"]["code"], -32601);
    // 关闭服务器端的写入端，读取任务结束，应答任务随之退出。
    let closed = tokio::time::timeout(Duration::from_secs(2), h.to_client.shutdown()).await;
    let ended = tokio::time::timeout(Duration::from_secs(2), serving).await;
    let _ = ended.expect("the serving task ends").unwrap();
    let _ = closed;
}
