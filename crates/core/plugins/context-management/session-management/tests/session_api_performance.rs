//! 会话接口在大目录与大会话下的性能回归基准（默认 `#[ignore]`，手动执行）：
//! ```text
//! cargo test -p codeagent-plugin-session-management --test session_api_performance -- --ignored --nocapture
//! ```
//! 可通过 `SESSION_API_PERF_DIR_SESSIONS`、`SESSION_API_PERF_LARGE_MIB` 放大规模。
//! 测试同时校验列表分页/搜索/详情/消息分页/角色过滤/导出等接口的返回正确性，并打印耗时。

#[path = "support/mod.rs"]
mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use agent_plugin_http::Method;
use axum::body::Body;
use axum::extract::Request;
use codeagent_plugin_session_management::ContextServiceSnapshot;
use context_management_contracts::SessionId;
use context_management_contracts::session::service::SessionService;
use serde_json::{Value, json};
use support::http::{RecordedRoutes, wait_for_route};
use support::real_process::boot;

fn env_usize(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

fn env_f64(name: &str, default: f64) -> f64 {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

fn uuid_from_int(value: u128) -> SessionId {
    let bytes = value.to_be_bytes();
    let hex = bytes
        .iter()
        .flat_map(|byte| format!("{byte:02x}").into_bytes())
        .collect::<Vec<u8>>();
    let text = String::from_utf8(hex).unwrap();
    SessionId::from(format!(
        "{}-{}-{}-{}-{}",
        &text[0..8],
        &text[8..12],
        &text[12..16],
        &text[16..20],
        &text[20..32]
    ))
}

fn seed_meta(home: &Path, rows: &[(SessionId, String, u64)]) {
    let connection = rusqlite::Connection::open(home.join("session_meta.db")).unwrap();
    connection
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS session_meta (
                session_id TEXT NOT NULL,
                plugin_name TEXT NOT NULL,
                name TEXT NOT NULL,
                value TEXT NOT NULL,
                transcript_revision INTEGER NOT NULL,
                metadata_projection_revision INTEGER NOT NULL,
                projection_version INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                PRIMARY KEY (session_id, plugin_name, name)
            );
            CREATE INDEX IF NOT EXISTS idx_session_meta_session ON session_meta (session_id);
            CREATE TABLE IF NOT EXISTS session_meta_checkpoint (
                session_id TEXT PRIMARY KEY,
                transcript_revision INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );",
        )
        .unwrap();
    let now = 1_797_000_000_000_i64;
    for (session_id, title, revision) in rows {
        connection
            .execute(
                "INSERT OR REPLACE INTO session_meta
                 (session_id, plugin_name, name, value, transcript_revision, metadata_projection_revision, projection_version, updated_at)
                 VALUES (?1, 'session-meta-title', 'first_prompt', ?2, ?3, 0, 1, ?4)",
                rusqlite::params![session_id.as_str(), serde_json::to_string(title).unwrap(), *revision as i64, now],
            )
            .unwrap();
        connection
            .execute(
                "INSERT OR REPLACE INTO session_meta_checkpoint (session_id, transcript_revision, updated_at)
                 VALUES (?1, ?2, ?3)",
                rusqlite::params![session_id.as_str(), *revision as i64, now],
            )
            .unwrap();
    }
}

fn write_small_session(
    home: &Path,
    cwd: &Path,
    session_id: &SessionId,
    title: &str,
) -> (PathBuf, Vec<Value>) {
    let project_dir = home.join("projects").join("perf-small");
    fs::create_dir_all(&project_dir).unwrap();
    let path = project_dir.join(format!("{}.v2.jsonl", session_id.as_str()));
    let timestamp = "2026-12-19T00:00:00.000Z";
    let lines = parse_json_lines([
        json!({
            "type": "system", "subtype": "init", "format": 2, "uuid": "perf-init",
            "timestamp": timestamp, "cwd": cwd, "version": "0.0.1", "revision": 0,
            "msg_count": 0
        }),
        json!({
            "type": "user", "uuid": "perf-u1", "timestamp": timestamp,
            "isSidechain": false, "cwd": cwd, "userType": "external",
            "version": "0.0.1", "revision": 1, "msg_count": 1,
            "message": {"role": "user", "content": title}
        }),
        json!({
            "type": "assistant", "uuid": "perf-a1", "timestamp": timestamp,
            "isSidechain": false, "cwd": cwd, "userType": "external",
            "version": "0.0.1", "revision": 2, "msg_count": 2,
            "message": {"role": "assistant", "content": [{"type": "text", "text": format!("answer-{title}")}]}
        }),
        json!({
            "type": "user", "uuid": "perf-u2", "timestamp": timestamp,
            "isSidechain": false, "cwd": cwd, "userType": "external",
            "version": "0.0.1", "revision": 3, "msg_count": 3,
            "message": {"role": "user", "content": "follow-up"}
        }),
    ]);
    let mut body = String::new();
    for line in &lines {
        body.push_str(&serde_json::to_string(line).unwrap());
        body.push('\n');
    }
    fs::write(&path, body).unwrap();
    (path, lines)
}

fn parse_json_lines<const N: usize>(items: [Value; N]) -> Vec<Value> {
    items.into_iter().collect()
}

fn write_large_session(
    home: &Path,
    cwd: &Path,
    session_id: &SessionId,
    target_bytes: usize,
) -> (PathBuf, u64) {
    let project_dir = home.join("projects").join("perf-large");
    fs::create_dir_all(&project_dir).unwrap();
    let path = project_dir.join(format!("{}.v2.jsonl", session_id.as_str()));
    let init = json!({
        "type": "system", "subtype": "init", "format": 2, "uuid": "large-init",
        "timestamp": "2026-12-19T00:00:00.000Z", "cwd": cwd, "version": "0.0.1",
        "revision": 0, "msg_count": 0
    });
    let first = json!({
        "type": "user", "format": 2, "uuid": "large-first",
        "timestamp": "2026-12-19T00:00:00.000Z", "isSidechain": false,
        "cwd": cwd, "userType": "external", "version": "0.0.1", "revision": 1,
        "msg_count": 1, "message": {"role": "user", "content": "bulk-message-1"}
    });
    let line_len = serde_json::to_string(&first).unwrap().len() + 1;
    let count = (target_bytes / line_len).max(1);
    let mut file = fs::File::create(&path).unwrap();
    use std::io::Write;
    writeln!(file, "{}", serde_json::to_string(&init).unwrap()).unwrap();
    writeln!(file, "{}", serde_json::to_string(&first).unwrap()).unwrap();
    let cwd_json = serde_json::to_string(&cwd.display().to_string()).unwrap();
    for index in 2..=count {
        writeln!(
            file,
            "{{\"type\":\"user\",\"format\":2,\"uuid\":\"bulk-{index}\",\"timestamp\":\"2026-12-19T00:00:00.000Z\",\"isSidechain\":false,\"cwd\":{cwd_json},\"userType\":\"external\",\"version\":\"0.0.1\",\"revision\":{index},\"msg_count\":{index},\"message\":{{\"role\":\"user\",\"content\":\"bulk-message-{index}\"}}}}"
        )
        .unwrap();
    }
    (path, count as u64)
}

async fn route_call(routes: &RecordedRoutes, route: (Method, &str), path: &str) -> (u16, Vec<u8>) {
    let router = routes
        .router(route.0.clone(), route.1)
        .unwrap_or_else(|| panic!("route {route:?} was not registered"));
    let request = Request::builder()
        .method(route.0.clone())
        .uri(path)
        .body(Body::empty())
        .unwrap();
    let response = tower::ServiceExt::oneshot(router, request).await.unwrap();
    let status = response.status().as_u16();
    let bytes = http_body_util::BodyExt::collect(response.into_body())
        .await
        .unwrap()
        .to_bytes()
        .to_vec();
    (status, bytes)
}

async fn timed_route(
    label: &str,
    routes: &RecordedRoutes,
    route: (Method, &str),
    path: &str,
) -> (u16, Vec<u8>, Duration) {
    let started = Instant::now();
    let (status, bytes) = route_call(routes, route, path).await;
    let elapsed = started.elapsed();
    println!(
        "PERF {label}: status={status} bytes={} elapsed={:.3}s",
        bytes.len(),
        elapsed.as_secs_f64()
    );
    (status, bytes, elapsed)
}

#[tokio::test]
#[ignore = "performance benchmark: run explicitly with --ignored"]
async fn session_list_and_detail_perf_on_large_directory() {
    let home = tempfile::tempdir().unwrap();
    let workspace = home.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let session_count = env_usize("SESSION_API_PERF_DIR_SESSIONS", 500);
    let mut seeds = Vec::with_capacity(session_count);
    for index in 0..session_count {
        let session_id = uuid_from_int(index as u128 + 1);
        let title = format!("question-{index}");
        write_small_session(home.path(), &workspace, &session_id, &title);
        seeds.push((session_id.clone(), title, 3));
    }
    seed_meta(home.path(), &seeds);

    let routes = RecordedRoutes::default();
    let process = boot(home.path(), Some(routes.clone())).await;
    process.assert_started();
    assert!(
        wait_for_route(&routes, Method::GET, "/api/v2/session").await,
        "session list route should be registered"
    );

    let list_route = (Method::GET, "/api/v2/session");
    let (status, body, elapsed) = timed_route(
        "list_page",
        &routes,
        list_route.clone(),
        "/api/v2/session?scope=all&limit=50",
    )
    .await;
    assert_eq!(status, 200);
    let page: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(page.as_array().unwrap().len(), 50.min(session_count));
    assert!(
        elapsed < Duration::from_secs(30),
        "list page exceeded hard ceiling: {elapsed:?}"
    );

    let (status, body, _) = timed_route(
        "list_page_offset",
        &routes,
        list_route.clone(),
        &format!(
            "/api/v2/session?scope=all&limit=50&offset={}",
            session_count / 2
        ),
    )
    .await;
    assert_eq!(status, 200);
    let page: Value = serde_json::from_slice(&body).unwrap();
    assert!(page.as_array().unwrap().len() <= 50);

    let (status, body, _) = timed_route(
        "list_search",
        &routes,
        list_route.clone(),
        "/api/v2/session?scope=all&limit=20&search=question-1",
    )
    .await;
    assert_eq!(status, 200);
    let page: Value = serde_json::from_slice(&body).unwrap();
    assert!(!page.as_array().unwrap().is_empty());

    let target = uuid_from_int((session_count / 2) as u128 + 1);
    let (status, body, elapsed) = timed_route(
        "get_detail_cold",
        &routes,
        (Method::GET, "/api/v2/session/{sessionID}"),
        &format!("/api/v2/session/{}", target.as_str()),
    )
    .await;
    assert_eq!(status, 200);
    let detail: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(detail["id"], target.as_str());
    assert!(elapsed < Duration::from_secs(10));

    let (status, body, _) = timed_route(
        "message_page",
        &routes,
        (Method::GET, "/api/v2/session/{sessionID}/message"),
        &format!("/api/v2/session/{}/message?limit=2", target.as_str()),
    )
    .await;
    assert_eq!(status, 200);
    let page: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(page["data"].as_array().unwrap().len(), 2);

    process.shutdown().await;
}

#[tokio::test]
#[ignore = "performance benchmark: run explicitly with --ignored"]
async fn large_session_message_and_export_perf() {
    let home = tempfile::tempdir().unwrap();
    let workspace = home.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let large_mib = env_f64("SESSION_API_PERF_LARGE_MIB", 16.0);
    let session_id = uuid_from_int(0xABCDEF123456);
    let (path, last_revision) = write_large_session(
        home.path(),
        &workspace,
        &session_id,
        (large_mib * 1024.0 * 1024.0) as usize,
    );
    seed_meta(
        home.path(),
        &[(
            session_id.clone(),
            "large-session".to_owned(),
            last_revision,
        )],
    );

    let routes = RecordedRoutes::default();
    let process = boot(home.path(), Some(routes.clone())).await;
    process.assert_started();
    assert!(
        wait_for_route(&routes, Method::GET, "/api/v2/session/{sessionID}").await,
        "session detail route should be registered"
    );

    let message_route = (Method::GET, "/api/v1/session/{sessionID}/message");
    let message_path = format!("/api/v1/session/{}/message", session_id.as_str());
    let (status, bytes, cold) = timed_route(
        "large_message_cold",
        &routes,
        message_route.clone(),
        &message_path,
    )
    .await;
    assert_eq!(status, 200);
    assert!(!bytes.is_empty());
    let (status, bytes, warm) = timed_route(
        "large_message_warm",
        &routes,
        message_route.clone(),
        &message_path,
    )
    .await;
    assert_eq!(status, 200);
    assert!(!bytes.is_empty());
    assert!(
        cold < Duration::from_secs(60) && warm < Duration::from_secs(30),
        "large message exceeded hard ceiling: cold={cold:?} warm={warm:?}"
    );

    let (status, body, limit_elapsed) = timed_route(
        "large_message_limit",
        &routes,
        message_route.clone(),
        &format!("{message_path}?limit=10"),
    )
    .await;
    assert_eq!(status, 200);
    let page: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(page["data"].as_array().unwrap().len(), 10);
    assert!(
        limit_elapsed < Duration::from_secs(60),
        "large paginated message exceeded hard ceiling: {limit_elapsed:?}"
    );

    let (status, body, _) = timed_route(
        "large_message_role_limit",
        &routes,
        message_route,
        &format!("{message_path}?role=user&limit=5"),
    )
    .await;
    assert_eq!(status, 200);
    let page: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(page["data"].as_array().unwrap().len(), 5);
    assert!(
        page["data"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["info"]["role"] == "user")
    );

    let (status, body, _) = timed_route(
        "large_detail",
        &routes,
        (Method::GET, "/api/v2/session/{sessionID}"),
        &format!("/api/v2/session/{}", session_id.as_str()),
    )
    .await;
    assert_eq!(status, 200);
    let detail: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(detail["id"], session_id.as_str());

    let sessions = process.root.service_snapshot::<SessionService>().unwrap();
    let export_started = Instant::now();
    let exported = sessions
        .api
        .export_session(&session_id, Some("perf-export.txt"))
        .await
        .unwrap();
    println!(
        "PERF large_export: bytes={} elapsed={:.3}s",
        exported.byte_size,
        export_started.elapsed().as_secs_f64()
    );
    assert!(exported.byte_size > 0);
    assert!(path.exists());

    process.shutdown().await;
}
