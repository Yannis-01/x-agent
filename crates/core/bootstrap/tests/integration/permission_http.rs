//! 通过真实回环 HTTP 核对 SDK 权限接口：两个插件随服务端启动，出入参符合 SDK 的定义。

use codeagent_plugin_cac_llm::{CatalogConfig, ProviderRegistration};
use codeagent_plugin_model_providers::LoopbackModelProvider;
use core_bootstrap::LocalService;
use core_contracts::ModelRef;
use serde_json::{Value, json};
use std::{io, net::SocketAddr, path::Path, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::oneshot,
    task::JoinHandle,
    time::timeout,
};

const AUTH: &str = "local-permission-http-test";
const DEADLINE: Duration = Duration::from_secs(10);
const RULES: &str = "/api/v2/permission/rules";

/// SDV for the SDK permission routes.
/// # Brief
/// Pending list and reply answer under v1 and v2, rules answer under v2 only with the SDK field
/// names, an unknown request is 404, and a request without a token is 401.
#[tokio::test]
async fn sdv_sdk_permission_routes() {
    let directory = tempfile::tempdir().unwrap();
    let (address, stop, server) = start(directory.path()).await;

    // 待审批列表：v1 和 v2 都可以访问，返回数组。
    for path in ["/api/v1/permission", "/api/v2/permission"] {
        let (status, pending) = request(address, None, "GET", path, None).await;
        assert_eq!(status, 200, "{pending}");
        assert!(pending.is_array(), "{pending}");
    }
    // 规则接口只登记在 v2。
    let (status, _) = request(address, None, "GET", "/api/v1/permission/rules", None).await;
    assert_eq!(status, 404);
    let (status, rules) = request(address, None, "GET", RULES, None).await;
    assert_eq!(status, 200, "{rules}");
    assert!(rules["rules"].is_array(), "{rules}");

    // 新增一条规则：写入临时目录下的项目本地配置，字段名与 SDK 定义一致。
    let added = json!({
        "source": "localSettings",
        "ruleBehavior": "allow",
        "ruleValue": {"toolName": "Bash", "ruleContent": "git status"},
        "directory": directory.path().to_string_lossy(),
    });
    let (status, receipt) = request(address, None, "POST", RULES, Some(added.clone())).await;
    assert_eq!(status, 200, "{receipt}");
    assert_eq!(receipt["success"], true, "{receipt}");
    assert_eq!(receipt["rule"]["rawRuleString"], "Bash(git status)");
    assert_eq!(receipt["rule"]["ruleBehavior"], "allow");
    assert_eq!(receipt["rule"]["editable"], true);
    // 列表按同一个目录查询，才能看到刚写入这个目录的规则。
    let scoped = format!("{RULES}?directory={}", encode(directory.path()));
    let (status, rules) = request(address, None, "GET", &scoped, None).await;
    assert_eq!(status, 200, "{rules}");
    assert!(
        rules["rules"]
            .as_array()
            .unwrap()
            .iter()
            .any(|rule| rule["rawRuleString"] == "Bash(git status)"),
        "{rules}"
    );

    // 删除刚新增的规则。
    let mut deleted = added.clone();
    deleted.as_object_mut().unwrap().remove("ruleValue");
    deleted["rawRuleString"] = json!("Bash(git status)");
    let (status, result) = request(address, None, "DELETE", RULES, Some(deleted)).await;
    assert_eq!(status, 200, "{result}");
    assert_eq!(result, true, "{result}");

    // 回复一个不存在的请求按幂等语义返回 200 true，与 3.2 基线一致。
    let reply = json!({"reply": "once", "message": "ok"});
    let (status, body) = request(
        address,
        None,
        "POST",
        "/api/v1/permission/missing/reply",
        Some(reply.clone()),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body, true, "{body}");
    let (status, _) = request(
        address,
        None,
        "POST",
        "/api/v2/permission/missing/reply",
        Some(reply),
    )
    .await;
    assert_eq!(status, 200);

    // 没有令牌的请求被拒绝。
    let (status, _) = request(address, Some(""), "GET", "/api/v1/permission", None).await;
    assert_eq!(status, 401);

    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();
}

async fn start(directory: &Path) -> (SocketAddr, oneshot::Sender<()>, JoinHandle<io::Result<()>>) {
    let service = LocalService::open(directory, "127.0.0.1:0".parse().unwrap(), AUTH)
        .await
        .unwrap();
    let address = service.local_addr().unwrap();
    let gateway = service.artifact_gateway();
    // 这里不发起模型请求；目录只是服务启动需要的最小配置。
    let route =
        LoopbackModelProvider::new("127.0.0.1:9".parse().unwrap(), "model-a", Some("key-a"))
            .unwrap()
            .with_dispatch_fingerprint(None);
    let config = CatalogConfig {
        default: ModelRef {
            provider_id: Some("first".into()),
            model_id: "model-a".into(),
        },
        providers: [ProviderRegistration {
            id: "first".into(),
            name: "first".into(),
            models: [("model-a".into(), route)].into(),
        }]
        .into(),
    };
    let (stop, stopped) = oneshot::channel();
    let server = tokio::spawn(service.serve_with_model_catalog(config, gateway, async {
        let _ = stopped.await;
    }));
    (address, stop, server)
}

/// 把路径编码成查询参数的值。
fn encode(path: &Path) -> String {
    path.to_string_lossy()
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.' | '~') {
                character.to_string()
            } else {
                format!("%{:02X}", character as u32)
            }
        })
        .collect()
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

/// SDV for the SDK permission rejections.
/// # Brief
/// An unknown rule behavior in the query string and a rule request for a directory that does not
/// exist both answer 400 with the shared JSON error envelope; the first has the `validation`
/// code, the second `permission.invalid_request`.
#[tokio::test]
async fn sdv_sdk_permission_rejections_share_the_error_envelope() {
    let directory = tempfile::tempdir().unwrap();
    let (address, stop, server) = start(directory.path()).await;

    let (status, body) = request(
        address,
        None,
        "GET",
        "/api/v2/permission/rules?behavior=bogus",
        None,
    )
    .await;
    assert_eq!(status, 400, "{body}");
    assert_eq!(body["code"], "validation", "{body}");

    let missing = directory.path().join("not-created");
    let added = json!({
        "source": "localSettings",
        "ruleBehavior": "allow",
        "ruleValue": {"toolName": "Bash", "ruleContent": "git status"},
        "directory": missing.to_string_lossy(),
    });
    let (status, body) = request(address, None, "POST", RULES, Some(added)).await;
    assert_eq!(status, 400, "{body}");
    assert_eq!(body["code"], "permission.invalid_request", "{body}");

    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();
}

/// SDV for the SDK explain route.
/// # Brief
/// `GET /api/v2/permission/{requestID}/explain` is routed and answers with the SDK result when the
/// approval plugin published an explainer; the v1 prefix has no such route.
#[tokio::test]
async fn sdv_sdk_permission_explain_is_routed() {
    let directory = tempfile::tempdir().unwrap();
    let (address, stop, server) = start(directory.path()).await;

    // 测试环境没有发起过审批请求：解释服务返回未生成，接口按 SDK 定义返回 200 和失败结果。
    let (status, body) = request(
        address,
        None,
        "GET",
        "/api/v2/permission/missing/explain",
        None,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["success"], false, "{body}");
    assert!(body.get("explanation").is_none(), "{body}");
    assert!(body["error"].is_string(), "{body}");

    // SDK 只在 v2 定义了这个接口。
    let (status, body) = request(
        address,
        None,
        "GET",
        "/api/v1/permission/missing/explain",
        None,
    )
    .await;
    assert_eq!(status, 404, "{body}");

    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();
}

/// SDV for the working-directory routes.
/// # Brief
/// A directory added to a session without persisting is listed with the session source ahead of
/// any configured directories, removing it drops it from the list, removing it again is 404. A
/// missing directory and a relative path are 400; v1 has no such route.
#[tokio::test]
async fn sdv_working_directory_routes() {
    let directory = tempfile::tempdir().unwrap();
    let (address, stop, server) = start(directory.path()).await;
    let route = "/api/v2/session/working-directory-test/working-directory";
    let outside = tempfile::tempdir().unwrap();
    let outside = outside.keep();
    let outside_path = outside.to_string_lossy().into_owned();

    // 用户级配置里可能已有持久化目录，这里只关心本次添加的临时目录不在初始列表里。
    let (status, listed) = request(address, None, "GET", route, None).await;
    assert_eq!(status, 200, "{listed}");
    let initial = listed["directories"]
        .as_array()
        .expect("directories is an array")
        .clone();
    assert!(
        initial.iter().all(|item| item["path"] != outside_path),
        "{initial:?}"
    );

    let (status, added) = request(
        address,
        None,
        "POST",
        route,
        Some(json!({"path": outside_path, "persist": false})),
    )
    .await;
    assert_eq!(status, 200, "{added}");
    let items = added["directories"]
        .as_array()
        .expect("directories is an array");
    assert_eq!(items.len(), initial.len() + 1, "{added}");
    assert_eq!(
        items[0],
        json!({"path": outside_path, "source": "session"}),
        "{added}"
    );
    assert!(
        items[1..].iter().all(|item| initial.contains(item)),
        "{added}"
    );

    let (status, listed) = request(address, None, "GET", route, None).await;
    assert_eq!(status, 200, "{listed}");
    let items = listed["directories"]
        .as_array()
        .expect("directories is an array");
    assert_eq!(items.len(), initial.len() + 1, "{listed}");
    assert_eq!(
        items[0],
        json!({"path": outside_path, "source": "session"}),
        "{listed}"
    );
    assert!(
        items[1..].iter().all(|item| initial.contains(item)),
        "{listed}"
    );

    let (status, removed) = request(
        address,
        None,
        "DELETE",
        route,
        Some(json!({"path": outside_path})),
    )
    .await;
    assert_eq!(status, 200, "{removed}");
    assert_eq!(
        removed["directories"].as_array().unwrap().len(),
        initial.len(),
        "{removed}"
    );

    let (status, listed) = request(address, None, "GET", route, None).await;
    assert_eq!(status, 200, "{listed}");
    assert_eq!(
        listed["directories"].as_array().unwrap().len(),
        initial.len(),
        "{listed}"
    );
    assert!(
        listed["directories"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["path"] != outside_path),
        "{listed}"
    );

    // 删除不存在的目录返回 404。
    let (status, _) = request(
        address,
        None,
        "DELETE",
        route,
        Some(json!({"path": outside_path})),
    )
    .await;
    assert_eq!(status, 404);

    // 添加不存在的目录返回 400，并在错误里说明路径不存在。
    let missing = directory.path().join("missing-directory");
    let (status, body) = request(
        address,
        None,
        "POST",
        route,
        Some(json!({"path": missing.to_string_lossy(), "persist": false})),
    )
    .await;
    assert_eq!(status, 400);
    assert!(
        body["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains("was not found")),
        "{body}"
    );

    // 相对路径返回 400。
    let (status, _) = request(
        address,
        None,
        "POST",
        route,
        Some(json!({"path": "relative", "persist": false})),
    )
    .await;
    assert_eq!(status, 400);

    // SDK 只在 v2 定义了这组接口。
    let (status, _) = request(
        address,
        None,
        "GET",
        "/api/v1/session/working-directory-test/working-directory",
        None,
    )
    .await;
    assert_eq!(status, 404);
    let (status, _) = request(
        address,
        None,
        "POST",
        "/api/v1/session/working-directory-test/working-directory",
        Some(json!({"path": outside_path, "persist": false})),
    )
    .await;
    assert_eq!(status, 404);

    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();
}
