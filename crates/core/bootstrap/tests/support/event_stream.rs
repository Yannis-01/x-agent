//! 客户端事件流（SSE）测试的共享辅助：打开事件流、读取帧。
use serde_json::Value;
use std::{net::SocketAddr, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::TcpStream,
    time::timeout,
};

/// 等待事件流上某一事件的时限。
pub const DEADLINE: Duration = Duration::from_secs(10);

/// 打开客户端事件流；服务尚未开始监听时重试。
pub async fn open_stream(address: SocketAddr, auth: &str) -> BufReader<TcpStream> {
    timeout(DEADLINE, async {
        loop {
            if let Ok(Ok(mut stream)) =
                timeout(Duration::from_millis(500), TcpStream::connect(address)).await
            {
                let _ = stream.set_nodelay(true);
                let request = format!(
                    "GET /api/v1/event HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {auth}\r\nAccept: text/event-stream\r\n\r\n"
                );
                if stream.write_all(request.as_bytes()).await.is_ok() {
                    let mut reader = BufReader::new(stream);
                    let mut first_line = String::new();
                    let mut ok = false;
                    loop {
                        let mut line = String::new();
                        match reader.read_line(&mut line).await {
                            Ok(0) | Err(_) => break,
                            Ok(_) => {}
                        }
                        if first_line.is_empty() {
                            first_line = line.clone();
                            ok = first_line.contains("200");
                        }
                        if line == "\r\n" {
                            break;
                        }
                    }
                    if ok {
                        return reader;
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the event stream did not open")
}

/// 读取事件流，直到出现指定类型的事件；返回它的 data 内容。
pub async fn next_event(reader: &mut BufReader<TcpStream>, expected: &str) -> Value {
    next_frame(reader, Some(expected))
        .await
        .unwrap_or_else(|| panic!("the stream closed before {expected}"))
        .1
}

/// 读取事件流，直到出现 `sentinel` 类型的事件。返回哨兵的 data 内容，以及在此之前
/// 读到的全部事件（类型与 data），用于断言某个事件没有出现或出现了几次。
pub async fn events_until(
    reader: &mut BufReader<TcpStream>,
    sentinel: &str,
) -> (Value, Vec<(String, Value)>) {
    let mut seen = Vec::new();
    loop {
        let Some((name, body)) = next_frame(reader, None).await else {
            panic!("the stream closed before {sentinel}");
        };
        if name == sentinel {
            return (body, seen);
        }
        seen.push((name, body));
    }
}

/// 读取下一帧并解析 data。`expected` 为 `Some` 时跳过其它类型；超时返回 `None`。
async fn next_frame(
    reader: &mut BufReader<TcpStream>,
    expected: Option<&str>,
) -> Option<(String, Value)> {
    let found = timeout(DEADLINE, async {
        let mut event = String::new();
        let mut data: Vec<String> = Vec::new();
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).await.unwrap() == 0 {
                return None;
            }
            let line = line.trim_end_matches(['\r', '\n']).to_owned();
            if let Some(name) = line.strip_prefix("event: ") {
                event = name.trim().to_owned();
            } else if let Some(value) = line.strip_prefix("data: ") {
                data.push(value.to_owned());
            }
            if line.is_empty() {
                let frame = (!data.is_empty()).then(|| (event.clone(), data.join("\n")));
                event.clear();
                data.clear();
                if let Some((name, body)) = frame
                    && expected.is_none_or(|expected| name == expected)
                {
                    return Some((name, body));
                }
            }
        }
    })
    .await;
    let (name, body) = found.unwrap_or_else(|_| {
        panic!(
            "timed out waiting for {}",
            expected.unwrap_or("the next event")
        )
    })?;
    Some((name, serde_json::from_str(&body).unwrap()))
}
