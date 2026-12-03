//! Skill / command / slash-command endpoints over a real TCP socket.
//!
//! The router-level tests in `core-bootstrap` use `tower::oneshot`, which
//! skips TCP, HTTP framing and the real JSON codec. This suite drives the
//! actual `LocalService` the way a client does, so it proves the endpoints are
//! wired into the production composition root and speak the wire protocol.
//!
//! It deliberately asserts protocol shape, not catalogue contents: the
//! production roots come from `~/.cac` and `<cwd>/.cac`, which this test
//! cannot isolate without a process-global environment change.

use core_bootstrap::LocalService;
use std::{future::pending, net::SocketAddr, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};

const LAUNCHER: &str = "skill-command-smoke-fixture";

/// Minimal HTTP/1.1 client: one request per connection, closes afterwards.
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
    // Wait for the listener to accept before the first request.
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

    // (method, path, expected status with a valid token)
    let cases = [
        ("GET", "/api/v1/skills", 200),
        ("GET", "/api/v1/commands", 200),
        ("GET", "/api/v1/commands/all", 200),
        ("GET", "/api/v1/slash-commands", 200),
        ("GET", "/api/v1/skills/does-not-exist/exists", 200),
        ("GET", "/api/v1/skills/does-not-exist/detail", 404),
        ("GET", "/api/v1/commands/does-not-exist", 404),
        ("DELETE", "/api/v1/skills/does-not-exist", 404),
        ("DELETE", "/api/v1/commands/does-not-exist", 404),
        ("POST", "/api/v1/skills/does-not-exist/disable", 404),
    ];
    for (method, path, want) in cases {
        let (status, body) = request(address, method, path, Some(LAUNCHER), None).await;
        assert_eq!(status, want, "{method} {path} -> {body}");
    }

    // Response envelopes match the wire DTOs.
    let (_, skills) = request(address, "GET", "/api/v1/skills", Some(LAUNCHER), None).await;
    assert!(skills["skills"].is_array(), "{skills}");
    for s in skills["skills"].as_array().unwrap() {
        asset_shape(s, &["name", "description", "scope", "enabled", "path"]);
        assert!(
            s["scope"] == "user" || s["scope"] == "project",
            "scope must be user|project: {s}"
        );
    }
    let (_, commands) = request(address, "GET", "/api/v1/commands", Some(LAUNCHER), None).await;
    assert!(commands["commands"].is_array());
    for c in commands["commands"].as_array().unwrap() {
        asset_shape(c, &["name", "description", "scope", "path"]);
    }
    let (_, slash) = request(
        address,
        "GET",
        "/api/v1/slash-commands",
        Some(LAUNCHER),
        None,
    )
    .await;
    assert!(slash["commands"].is_array());
    for c in slash["commands"].as_array().unwrap() {
        asset_shape(c, &["name", "description", "aliases"]);
    }
    // Every discovered skill is also a slash command: that is the `/<name>` contract.
    let skill_names: Vec<&str> = skills["skills"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| s["enabled"] == true)
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    let slash_names: Vec<&str> = slash["commands"]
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
        ("GET", "/api/v1/skills"),
        ("GET", "/api/v1/commands"),
        ("GET", "/api/v1/slash-commands"),
        ("POST", "/api/v1/slash-commands/execute"),
        ("POST", "/api/v1/skills/validate"),
        ("DELETE", "/api/v1/skills/x"),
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

    // Unknown command: the error envelope is valid JSON with a stable code.
    let (status, body) = request(
        address,
        "POST",
        "/api/v1/slash-commands/execute",
        Some(LAUNCHER),
        Some(&serde_json::json!({ "line": "/definitely-not-registered" })),
    )
    .await;
    assert_eq!(status, 404, "{body}");
    assert_eq!(body["code"], "not_found");

    // Malformed input is a validation error, not a 500.
    let (status, body) = request(
        address,
        "POST",
        "/api/v1/slash-commands/execute",
        Some(LAUNCHER),
        Some(&serde_json::json!({ "line": "no-leading-slash" })),
    )
    .await;
    assert_eq!(status, 400, "{body}");
    assert_eq!(body["code"], "validation");

    // Validate reports structured issues for an unreadable path.
    let (status, body) = request(
        address,
        "POST",
        "/api/v1/skills/validate",
        Some(LAUNCHER),
        Some(&serde_json::json!({ "path": "Z:/definitely/missing/skill.md" })),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["report"]["valid"], false);
    assert!(body["report"]["issues"].is_array());

    serve.abort();
}

#[tokio::test]
async fn enable_and_disable_persist_through_the_real_data_directory() {
    let (address, directory, serve) = start().await;
    let (_, skills) = request(address, "GET", "/api/v1/skills", Some(LAUNCHER), None).await;
    let Some(skill) = skills["skills"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["enabled"] == true)
        .cloned()
    else {
        // Nothing on this machine to toggle; the persistence path is covered
        // by the router tests. Still prove the endpoint answers.
        let (status, _) = request(
            address,
            "POST",
            "/api/v1/skills/none/disable",
            Some(LAUNCHER),
            None,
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
        &format!("/api/v1/skills/{name}/disable"),
        Some(LAUNCHER),
        None,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["skill"]["enabled"], false);

    // The state file exists in the service's own data directory.
    let state = std::fs::read_to_string(directory.path().join("extensions/skills.json")).unwrap();
    assert!(
        state.contains(name),
        "disabled set must be persisted: {state}"
    );

    // Restore so the developer's machine is left as it was found.
    let (status, _) = request(
        address,
        "POST",
        &format!("/api/v1/skills/{name}/enable"),
        Some(LAUNCHER),
        None,
    )
    .await;
    assert_eq!(status, 200);
    serve.abort();
}
