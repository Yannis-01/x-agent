//! 旁路提问端点的黑盒验证：启动真实服务（完整内置插件栈）经真实回环 HTTP 核对契约行为。
//!
//! # Brief
//! `POST /api/v2/session/{sessionID}/side-question` 在真实服务里可被路由到，并满足：
//!
//! - 无启动令牌 401；
//! - 会话 ID 不是 UUID 形状 400、问题只含空白 400；
//! - 已创建但未跑过一轮的会话**不是** 404：句柄由 `create_session_context` 恢复后进入模型调用边；
//!   本机没有配置模型凭据，因此按业务终态（`no-response` 或 `api-error`）返回，绝不 5xx；
//! - 不存在的会话 404；
//! - 契约只定义 v2，v1 下没有该路由。
//!
//! 这里只断言「真实服务里这条边的行为」，`ok` 分支需要真实模型凭据，由 crate 内的组装测试覆盖。

use core_bootstrap::LocalService;
use serde_json::{Value, json};
use std::{io, net::SocketAddr, path::Path, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::oneshot,
    task::JoinHandle,
    time::timeout,
};

const AUTH: &str = "local-side-question-test";
const DEADLINE: Duration = Duration::from_secs(15);

/// 已创建的会话（UUID 形状，契约与端点同一口径）。
const SESSION: &str = "1f2e3d4c-5b6a-6978-8796-a5b4c3d2e1f0";
/// 从未创建的会话。
const UNKNOWN: &str = "00000000-0000-4000-8000-000000000000";

#[tokio::test]
async fn sdv_side_question_reports_business_terminal_states_over_loopback() {
    let directory = tempfile::tempdir().unwrap();
    let (address, stop, server) = start(directory.path()).await;
    // 服务开始监听后路由仍在装配：等会话列表接口可用再发业务请求。
    timeout(DEADLINE, async {
        loop {
            let (status, _) = request(address, None, "GET", "/api/v1/session", None).await;
            if status == 200 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("真实服务应在时限内就绪");

    // 建会话：旁路提问的目标必须真实存在。
    let created = json!({ "sessionId": SESSION });
    let (status, body) = request(address, None, "POST", "/api/v1/session", Some(created)).await;
    assert_eq!(status, 200, "创建会话失败：{body}");

    let path =
        |session: &str, version: &str| format!("/api/{version}/session/{session}/side-question");

    // 主路径：端点存在、契约判别、会话 ID 回显。
    let question = json!({ "question": "我们现在在做什么？" });
    let (status, body) = request(
        address,
        None,
        "POST",
        &path(SESSION, "v2"),
        Some(question.clone()),
    )
    .await;
    assert_eq!(status, 200, "旁路提问必须是业务响应而不是错误码：{body}");
    assert_eq!(body["sessionId"], SESSION, "响应必须回显会话 ID：{body}");
    let result = body["result"]
        .as_str()
        .unwrap_or_else(|| panic!("响应必须带 result 判别字段：{body}"));
    assert!(
        matches!(result, "no-response" | "api-error"),
        "未配置模型凭据时应按 no-response/api-error 收敛，而不是 ok：{body}"
    );

    // 未知会话：会话服务确认不存在后 404。
    let (status, body) = request(
        address,
        None,
        "POST",
        &path(UNKNOWN, "v2"),
        Some(question.clone()),
    )
    .await;
    assert_eq!(status, 404, "不存在的会话必须 404：{body}");
    assert_eq!(body["error"]["error_code"], "session.not_found", "{body}");

    // 非法会话 ID：参数错误 400（不是「会话不存在」）。
    let (status, body) = request(
        address,
        None,
        "POST",
        &path("not-a-session", "v2"),
        Some(question.clone()),
    )
    .await;
    assert_eq!(status, 400, "非法会话 ID 必须 400：{body}");

    // 空问题：契约要求至少一个字符，端点直接拒绝，不进入装配。
    let (status, body) = request(
        address,
        None,
        "POST",
        &path(SESSION, "v2"),
        Some(json!({ "question": "   " })),
    )
    .await;
    assert_eq!(status, 400, "空问题必须 400：{body}");

    // 无令牌：与其它会话端点同口径 401。
    let (status, _) = request(
        address,
        Some(""),
        "POST",
        &path(SESSION, "v2"),
        Some(question.clone()),
    )
    .await;
    assert_eq!(status, 401, "缺少启动令牌必须 401");

    // 契约只定义 v2：v1 下不应暴露该能力。
    let (status, body) = request(address, None, "POST", &path(SESSION, "v1"), Some(question)).await;
    assert!(
        !(200..300).contains(&status),
        "v1 没有该路由，不得返回成功：{status} {body}"
    );

    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();
}

/// 启动真实服务；旁路提问在没有模型凭据时按业务终态收敛，这里不需要模型目录。
async fn start(directory: &Path) -> (SocketAddr, oneshot::Sender<()>, JoinHandle<io::Result<()>>) {
    let service = LocalService::open(directory, "127.0.0.1:0".parse().unwrap(), AUTH)
        .await
        .unwrap();
    let address = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let server = tokio::spawn(async move {
        service
            .serve_until(async {
                let _ = stopped.await;
            })
            .await
    });
    (address, stop, server)
}

/// 发送一次请求；`token` 为 None 时带启动令牌，为空字符串时不带令牌。
async fn request(
    address: SocketAddr,
    token: Option<&str>,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> (u16, Value) {
    timeout(DEADLINE, async {
        let mut socket = TcpStream::connect(address).await.unwrap();
        let body = body.map_or_else(String::new, |value| value.to_string());
        let authorization = match token {
            None => format!("Authorization: Bearer {AUTH}\r\n"),
            Some(_) => String::new(),
        };
        let message = format!(
            "{method} {path} HTTP/1.1\r\nHost: {address}\r\n{authorization}Content-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        socket.write_all(message.as_bytes()).await.unwrap();
        let mut response = String::new();
        socket.read_to_string(&mut response).await.unwrap();
        let (headers, body) = response.split_once("\r\n\r\n").unwrap();
        let status = headers.split_whitespace().nth(1).unwrap().parse().unwrap();
        // 错误响应可能没有 JSON 正文，这时保留原始文本便于断言信息。
        let body = serde_json::from_str(body).unwrap_or_else(|_| Value::String(body.to_owned()));
        (status, body)
    })
    .await
    .unwrap()
}
