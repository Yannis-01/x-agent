//! //! 通过真实 TCP socket 测试 skill / command / slash-command 端点。
//!
//! //! `core-bootstrap` 里的路由级测试使用 `tower::oneshot`，跳过了 TCP、
//! //! HTTP 组帧和真实的 JSON 编解码。本套件以客户端的方式驱动真实的
//! //! `LocalService`，从而证明端点已接入生产组合根并能正确讲线协议。
//!
//!
//! //! 它刻意只断言协议形状，不断言目录内容：生产环境的根目录来自
//! //! `~/.cac` 和 `<cwd>/.cac`，本测试无法在不改动进程全局环境的前提下
//! //! 对其做隔离。

use core_bootstrap::LocalService;
use std::{future::pending, net::SocketAddr, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};

const LAUNCHER: &str = "skill-command-smoke-fixture";

/// /// 最小 HTTP/1.1 客户端：每个连接只发一个请求，随后关闭。
async fn request(
    address: SocketAddr,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Option<&serde_json::Value>,
) -> (u16, serde_json::Value) {
    let body = body.map_or_else(String::new, |v| v.to_string());
    let mut socket = TcpStream::connect(address).await.unwrap();
    let authorization =
        token.map_or_else(String::new, |t| format!("Authorization: Bearer {t}\r\n"));
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n{authorization}\
         Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    socket.write_all(request.as_bytes()).await.unwrap();
    let mut response = String::new();
    timeout(Duration::from_secs(5), socket.read_to_string(&mut response))
        .await
        .expect("server did not answer within 5s")
        .unwrap();
    let (head, body) = response.split_once("\r\n\r\n").unwrap();
    let status: u16 = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    let json = if body.trim().is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_str(body).unwrap_or_else(|e| panic!("invalid JSON `{body}`: {e}"))
    };
    (status, json)
}

async fn start() -> (
    SocketAddr,
    tempfile::TempDir,
    tokio::task::JoinHandle<std::io::Result<()>>,
) {
    let directory = tempfile::tempdir().unwrap();
    let service = LocalService::open(directory.path(), "127.0.0.1:0".parse().unwrap(), LAUNCHER)
        .await
        .unwrap();
    let address = service.local_addr().unwrap();
    let serve = tokio::spawn(service.serve_until(pending()));
    // // 等监听器开始接受连接后再发第一个请求。
    for _ in 0..50 {
        if TcpStream::connect(address).await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    (address, directory, serve)
}

fn asset_shape(v: &serde_json::Value, keys: &[&str]) {
    for k in keys {
        assert!(v.get(k).is_some(), "missing `{k}` in {v}");
    }
}

#[tokio::test]
async fn every_skill_command_and_slash_endpoint_is_reachable_over_tcp() {
    let (address, _directory, serve) = start().await;

    // // (方法, 路径, 带有效 token 时的预期状态码)
    let cases = [
        ("GET", "/api/v1/skill", 200),
        ("GET", "/api/v1/command", 200),
        ("GET", "/api/v1/command/all", 200),
        ("GET", "/api/v1/slash-command", 200),
        ("GET", "/api/v1/skill/exists?id=does-not-exist", 200),
        ("GET", "/api/v1/skill/detail?id=does-not-exist", 404),
        ("GET", "/api/v1/command/does-not-exist", 404),
        ("DELETE", "/api/v1/command/does-not-exist", 404),
    ];
    for (method, path, want) in cases {
        let (status, body) = request(address, method, path, Some(LAUNCHER), None).await;
        assert_eq!(status, want, "{method} {path} -> {body}");
    }

    // // 响应外层结构与 wire DTO 一致。
    let (_, skills) = request(address, "GET", "/api/v1/skill", Some(LAUNCHER), None).await;
    assert!(skills.is_array(), "{skills}");
    for s in skills.as_array().unwrap() {
        asset_shape(s, &["name", "description", "scope", "enabled", "location"]);
        assert!(
            s["scope"] == "user" || s["scope"] == "project",
            "scope must be user|project: {s}"
        );
    }
    let (_, commands) = request(address, "GET", "/api/v1/command", Some(LAUNCHER), None).await;
    assert!(commands.is_array());
    for c in commands.as_array().unwrap() {
        asset_shape(c, &["name", "description", "scope", "location"]);
    }
    let (_, slash) = request(
        address,
        "GET",
        "/api/v1/slash-command",
        Some(LAUNCHER),
        None,
    )
    .await;
    assert!(slash.is_array());
    for c in slash.as_array().unwrap() {
        asset_shape(c, &["name", "description", "aliases"]);
    }
    // // 每个发现的技能同时也是一条斜杠命令：这就是 `/<name>` 契约。
    let skill_names: Vec<&str> = skills
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| s["enabled"] == true)
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    let slash_names: Vec<&str> = slash
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    for name in &skill_names {
        assert!(
            slash_names.contains(name),
            "skill `{name}` must be registered as a slash command"
        );
    }

    serve.abort();
}

#[tokio::test]
async fn every_endpoint_rejects_a_missing_or_wrong_token_over_tcp() {
    let (address, _directory, serve) = start().await;
    let protected = [
        ("GET", "/api/v1/skill"),
        ("GET", "/api/v1/command"),
        ("GET", "/api/v1/slash-command"),
        ("POST", "/api/v1/slash-command/execute"),
        ("POST", "/api/v1/skill/validate"),
    ];
    for (method, path) in protected {
        let (status, _) = request(address, method, path, None, Some(&serde_json::json!({}))).await;
        assert_eq!(status, 401, "{method} {path} without token");
        let (status, _) = request(
            address,
            method,
            path,
            Some("not-the-token"),
            Some(&serde_json::json!({})),
        )
        .await;
        assert_eq!(status, 401, "{method} {path} with wrong token");
    }
    serve.abort();
}

#[tokio::test]
async fn slash_execute_round_trips_json_over_tcp() {
    let (address, _directory, serve) = start().await;

    // // 未知命令：错误外层结构是合法 JSON，并带有稳定的错误码。
    let (status, body) = request(
        address,
        "POST",
        "/api/v1/slash-command/execute",
        Some(LAUNCHER),
        Some(&serde_json::json!({ "line": "/definitely-not-registered" })),
    )
    .await;
    assert_eq!(status, 404, "{body}");
    assert_eq!(body["code"], "not_found");

    // // 格式错误的输入是校验错误，而不是 500。
    let (status, body) = request(
        address,
        "POST",
        "/api/v1/slash-command/execute",
        Some(LAUNCHER),
        Some(&serde_json::json!({ "line": "no-leading-slash" })),
    )
    .await;
    assert_eq!(status, 400, "{body}");
    assert_eq!(body["code"], "validation");

    // // 对不可读的路径，validate 返回结构化的问题列表。
    let (status, body) = request(
        address,
        "POST",
        "/api/v1/skill/validate",
        Some(LAUNCHER),
        Some(&serde_json::json!({ "filePath": "Z:/definitely/missing/skill.md" })),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["valid"], false);
    assert!(body["errors"].is_array());

    serve.abort();
}

#[tokio::test]
async fn enable_and_disable_persist_through_the_real_data_directory() {
    let (address, directory, serve) = start().await;
    let (_, skills) = request(address, "GET", "/api/v1/skill", Some(LAUNCHER), None).await;
    let Some(skill) = skills
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["enabled"] == true)
        .cloned()
    else {
        // // 本机上没有可切换的技能；持久化路径已由路由测试覆盖。
        // // 这里仍然证明端点能够正常应答。
        let (status, _) = request(
            address,
            "POST",
            "/api/v1/skill/disable",
            Some(LAUNCHER),
            Some(&serde_json::json!({ "id": "none" })),
        )
        .await;
        assert_eq!(status, 404);
        serve.abort();
        return;
    };
    let name = skill["name"].as_str().unwrap();

    let (status, body) = request(
        address,
        "POST",
        "/api/v1/skill/disable",
        Some(LAUNCHER),
        Some(&serde_json::json!({ "id": name })),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["success"], true);

    // // 状态文件位于服务自己的数据目录中。
    let state = std::fs::read_to_string(directory.path().join("extensions/skills.json")).unwrap();
    assert!(
        state.contains(name),
        "disabled set must be persisted: {state}"
    );

    // // 恢复状态，保证开发者的机器保持原样。
    let (status, _) = request(
        address,
        "POST",
        "/api/v1/skill/enable",
        Some(LAUNCHER),
        Some(&serde_json::json!({ "id": name })),
    )
    .await;
    assert_eq!(status, 200);
    serve.abort();
}
