//! A disconnected waiter must not cancel or resubmit the host-owned task.
use super::*;
use axum::{Json, Router, routing::post};
use codeagent_plugin_cac_llm::{CatalogConfig, ProviderRegistration};
use codeagent_plugin_model_providers::LoopbackModelProvider;
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    net::TcpListener,
    sync::{Notify, mpsc},
};

const PATH: &str = "/api/v2/host/headless";

// Startup includes plugin assembly and recovery. It has its own deadline,
// independent of the timeout for a business request to an already ready host.
async fn wait_ready(address: SocketAddr, headers: &str, deadline: tokio::time::Instant) {
    let probe = async {
        loop {
            let mut stream = TcpStream::connect(address).await.unwrap();
            let request = format!(
                "GET {PATH} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n{headers}\r\n"
            );
            stream.write_all(request.as_bytes()).await.unwrap();
            let mut status = String::new();
            BufReader::new(stream).read_line(&mut status).await.unwrap();
            if status.starts_with("HTTP/1.1 204") {
                return;
            }
            assert!(
                status.starts_with("HTTP/1.1 503") || status.starts_with("HTTP/1.1 404"),
                "unexpected readiness response {status}"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    tokio::time::timeout_at(deadline, probe)
        .await
        .expect("shared host did not become ready");
}

/// SDV: Disconnect preserves execution; stopping releases an active result waiter.
#[tokio::test]
async fn sdv_shared_submission_survives_disconnect_and_stop_releases_active_waiter() {
    let directory = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind(loopback()).await.unwrap();
    let provider =
        LoopbackModelProvider::new(listener.local_addr().unwrap(), "fixture", None).unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let resume = Arc::new(Notify::new());
    let (called, mut observed) = mpsc::unbounded_channel();
    let model = tokio::spawn({
        let calls = calls.clone();
        let resume = resume.clone();
        async move {
            let router = Router::new().route("/v1/chat/completions", post(move |Json(input): Json<Value>| {
                let calls = calls.clone();
                let resume = resume.clone();
                let called = called.clone();
                async move {
                    // Session metadata may request a title or a suggestion after
                    // the turn. Count and block every actual task invocation.
                    let auxiliary = input["messages"].as_array().is_some_and(|messages| {
                        messages.iter().any(|m| {
                            let content = m["content"].to_string();
                            content.contains("You will generate a short title")
                                || content.contains("You predict what the user will type next")
                        })
                    });
                    if !auxiliary {
                        calls.fetch_add(1, Ordering::SeqCst);
                        let _ = called.send(());
                        resume.notified().await;
                    }
                    Json(json!({"choices":[{"message":{"role":"assistant","content":"shared reply"},"finish_reason":"stop"}],"usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}}))
                }
            }));
            axum::serve(listener, router).await.unwrap();
        }
    });
    let service = LocalService::open(directory.path(), loopback(), TOKEN)
        .await
        .unwrap();
    let address = service.local_addr().unwrap();
    let gateway = service.artifact_gateway();
    let (stop, stopped) = oneshot::channel::<()>();
    let config = CatalogConfig {
        default: core_contracts::ModelRef {
            provider_id: Some("fixture-provider".into()),
            model_id: "fixture".into(),
        },
        providers: vec![ProviderRegistration {
            id: "fixture-provider".into(),
            name: "fixture".into(),
            models: [("fixture".into(), provider)].into(),
        }],
    };
    let running = tokio::spawn(service.serve_with_model_catalog(config, gateway, async {
        let _ = stopped.await;
    }));
    let headers = format!("Authorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\n");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    wait_ready(address, &headers, deadline).await;
    assert!(get(address, PATH, "").await.starts_with("HTTP/1.1 401"));
    assert!(
        get(address, &format!("{PATH}/absent/absent"), &headers)
            .await
            .starts_with("HTTP/1.1 404")
    );
    let handshake = "/api/v1/host/handshake";
    assert!(
        get(address, "/api/v1/host/status", "")
            .await
            .starts_with("HTTP/1.1 401")
    );
    for input in [
        json!({"protocol_range":"v2.0..v2.2"}),
        json!({"protocol_range":"v1.1..v1.0"}),
        json!({"protocol_range":"v1.0","required_capabilities":["missing"]}),
    ] {
        let reply = request(address, "POST", handshake, &headers, &input.to_string()).await;
        assert!(reply.starts_with("HTTP/1.1 426"), "{reply}");
    }
    let reply = request(address,"POST",handshake,&headers,
        r#"{"protocol_range":"v0.9..v2.0","client_type":"tui","required_capabilities":["host.stop.v1"]}"#).await;
    assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
    let view: Value = serde_json::from_str(reply.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(view["negotiated_protocol"], "v1.0");
    assert!(view.get("access_token").is_none());
    assert!(
        view["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|value| value == "sse.cursor.v1")
    );
    let status = get(address, "/api/v1/host/status", &headers).await;
    assert!(status.starts_with("HTTP/1.1 200"), "{status}");
    let status: Value = serde_json::from_str(status.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(view["boot_id"], status["boot_id"]);
    let mut stop_command = json!({"boot_id":view["boot_id"],"lifecycle_revision":view["lifecycle_revision"],"confirm":true});
    for (field, value, code) in [
        ("boot_id", json!("stale"), 409),
        ("lifecycle_revision", json!(1234), 409),
        ("confirm", json!(false), 400),
    ] {
        let old = stop_command[field].take();
        stop_command[field] = value;
        let reply = request(
            address,
            "POST",
            "/api/v1/host/stop",
            &headers,
            &stop_command.to_string(),
        )
        .await;
        assert!(reply.starts_with(&format!("HTTP/1.1 {code}")), "{reply}");
        stop_command[field] = old;
    }
    let workspace_query: String = workspace
        .path()
        .to_string_lossy()
        .as_bytes()
        .iter()
        .map(|byte| format!("%{byte:02X}"))
        .collect();
    let first_events = subscribe(address, &workspace_query, "").await;
    let mut second_events = subscribe(
        address,
        &workspace_query,
        "X-CodeAgent-Event-Cursor: v1\r\n",
    )
    .await;
    let cursor = timeout(Duration::from_secs(5), async {
        loop {
            let mut line = String::new();
            assert!(second_events.read_line(&mut line).await.unwrap() > 0);
            if let Some(data) = line.strip_prefix("data:") {
                let connected: Value = serde_json::from_str(data.trim()).unwrap();
                break connected["cursor"].as_str().unwrap().to_owned();
            }
        }
    })
    .await
    .unwrap();
    let body = json!({"execution_mode":"shared","prompt":"Say shared reply", "cwd":workspace.path(), "model":["fixture-provider","fixture"], "allowed_tools":[],"disallowed_tools":[],"replay_user_messages":false}).to_string();
    assert!(
        request(
            address,
            "POST",
            PATH,
            "Content-Type: application/json\r\n",
            &body
        )
        .await
        .starts_with("HTTP/1.1 401")
    );
    let accepted = request(address, "POST", PATH, &headers, &body).await;
    assert!(accepted.starts_with("HTTP/1.1 202"), "{accepted}");
    let receipt: Value = serde_json::from_str(accepted.split_once("\r\n\r\n").unwrap().1).unwrap();
    let path = format!(
        "{PATH}/{}/{}",
        receipt["session_id"].as_str().unwrap(),
        receipt["submission_id"].as_str().unwrap()
    );
    let waiter = tokio::spawn({
        let path = path.clone();
        let headers = headers.clone();
        async move { get(address, &path, &headers).await }
    });
    if timeout(Duration::from_secs(15), observed.recv())
        .await
        .is_err()
    {
        panic!(
            "model was not called: {}",
            get(address, &path, &headers).await
        );
    }
    waiter.abort();
    assert!(waiter.await.unwrap_err().is_cancelled());
    drop(first_events);
    resume.notify_one();
    let result = get(address, &path, &headers).await;
    assert!(result.starts_with("HTTP/1.1 200"), "{result}");
    let outcome: Value = serde_json::from_str(result.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(outcome["reply"], "shared reply");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let session_id = receipt["session_id"].as_str().unwrap();
    verify_media(directory.path(), session_id, address, &headers).await;
    let mut received = Vec::new();
    let events = timeout(Duration::from_secs(12), async {
        let mut types = std::collections::BTreeSet::new();
        let mut input = false;
        let mut reply = false;
        while !(input && reply && types.contains("session.status")) {
            let mut line = String::new();
            assert!(second_events.read_line(&mut line).await.unwrap() > 0);
            let Some(data) = line.strip_prefix("data:").map(str::trim) else {
                continue;
            };
            let Ok(event) = serde_json::from_str::<Value>(data) else {
                continue;
            };
            if !data.contains(session_id) {
                continue;
            }
            received.push(event.clone());
            types.insert(event["type"].as_str().unwrap_or_default().to_owned());
            if event["type"] == "message.part.updated" {
                let part = &event["properties"]["part"];
                if part["sessionID"] == session_id && part["type"] == "text" {
                    input |= part["text"] == "Say shared reply";
                    reply |= part["text"] == "shared reply";
                }
            }
        }
        types
    })
    .await
    .unwrap_or_else(|_| {
        panic!("the second client must observe input, progress and reply: {received:?}")
    });
    assert!(events.contains("message.updated"));
    drop(second_events);
    let mut replay = subscribe(
        address,
        &workspace_query,
        &format!("X-CodeAgent-Event-Cursor: v1\r\nLast-Event-ID: {cursor}\r\n"),
    )
    .await;
    timeout(Duration::from_secs(8), async {
        let mut id_seen = false;
        loop {
            let mut line = String::new();
            assert!(replay.read_line(&mut line).await.unwrap() > 0);
            if line.starts_with("id:") {
                id_seen = true;
            }
            if let Some(data) = line.strip_prefix("data:")
                && let Ok(event) = serde_json::from_str::<Value>(data.trim())
                && event["type"] == "message.part.updated"
                && event["properties"]["part"]["sessionID"] == session_id
                && event["properties"]["part"]["text"] == "Say shared reply"
            {
                assert!(id_seen);
                break;
            }
        }
    })
    .await
    .unwrap();
    drop(replay);
    let bad_view = get(
        address,
        "/api/v2/global/event",
        &format!("{headers}Last-Event-ID: {cursor}\r\n"),
    )
    .await;
    assert!(bad_view.starts_with("HTTP/1.1 409"), "{bad_view}");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(
        get(address, "/health", "")
            .await
            .starts_with("HTTP/1.1 200")
    );
    // No subscribers and no waiter: let the host finish before a fresh client
    // reads the result and history. A new waiter must not restart the model.
    let detached = request(address, "POST", PATH, &headers, &body).await;
    assert!(detached.starts_with("HTTP/1.1 202"), "{detached}");
    let saved: Value = serde_json::from_str(detached.split_once("\r\n\r\n").unwrap().1).unwrap();
    let sid = saved["session_id"].as_str().unwrap();
    let detached_path = format!("{PATH}/{sid}/{}", saved["submission_id"].as_str().unwrap());
    timeout(Duration::from_secs(10), observed.recv())
        .await
        .unwrap()
        .unwrap();
    resume.notify_one();
    let history_path = format!("/api/v2/session/{sid}/message?directory={workspace_query}");
    let verify = async {
        loop {
            let response = get(address, &history_path, &headers).await;
            assert!(response.starts_with("HTTP/1.1 200"), "{response}");
            let entries: Value =
                serde_json::from_str(response.split_once("\r\n\r\n").unwrap().1).unwrap();
            let messages = entries
                .as_array()
                .or_else(|| entries["data"].as_array())
                .expect("message list");
            let count_text = |text: &str| {
                messages
                    .iter()
                    .flat_map(|m| m["parts"].as_array().into_iter().flatten())
                    .filter(|part| part["text"] == text)
                    .count()
            };
            if count_text("shared reply") > 0 {
                assert_eq!(count_text("Say shared reply"), 1);
                assert_eq!(count_text("shared reply"), 1);
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    timeout(Duration::from_secs(12), verify)
        .await
        .expect("durable history");
    for _ in 0..2 {
        let reply = get(address, &detached_path, &headers).await;
        assert!(
            reply.starts_with("HTTP/1.1 200") && reply.contains("shared reply"),
            "{reply}"
        );
    }
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    // Keep a final execution blocked while its HTTP waiter observes shutdown.
    let accepted = request(address, "POST", PATH, &headers, &body).await;
    assert!(accepted.starts_with("HTTP/1.1 202"), "{accepted}");
    let receipt: Value = serde_json::from_str(accepted.split_once("\r\n\r\n").unwrap().1).unwrap();
    let path = format!(
        "{PATH}/{}/{}",
        receipt["session_id"].as_str().unwrap(),
        receipt["submission_id"].as_str().unwrap()
    );
    timeout(Duration::from_secs(10), observed.recv())
        .await
        .unwrap()
        .unwrap();
    let mut waiter = tokio::spawn({
        let headers = headers.clone();
        async move { get(address, &path, &headers).await }
    });
    assert!(
        timeout(Duration::from_millis(150), &mut waiter)
            .await
            .is_err()
    );
    let mut partial_post = TcpStream::connect(address).await.unwrap();
    partial_post.write_all(format!("POST {PATH} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\nContent-Length: 64\r\nExpect: 100-continue\r\n{headers}\r\n").as_bytes()).await.unwrap();
    // Hyper sends Continue only when the handler starts polling the body.
    let mut ready = [0u8; 25];
    timeout(Duration::from_secs(3), partial_post.read_exact(&mut ready))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&ready, b"HTTP/1.1 100 Continue\r\n\r\n");
    partial_post.write_all(b"{").await.unwrap();
    let stopping = request(
        address,
        "POST",
        "/api/v1/host/stop",
        &headers,
        &stop_command.to_string(),
    )
    .await;
    assert!(stopping.starts_with("HTTP/1.1 202"), "{stopping}");
    let waiting = timeout(Duration::from_secs(3), waiter)
        .await
        .unwrap()
        .unwrap();
    assert!(waiting.starts_with("HTTP/1.1 503"), "{waiting}");
    let mut partial_reply = String::new();
    timeout(
        Duration::from_secs(3),
        partial_post.read_to_string(&mut partial_reply),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(partial_reply.starts_with("HTTP/1.1 503"), "{partial_reply}");
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    resume.notify_one();
    let control: Value =
        serde_json::from_slice(&std::fs::read(directory.path().join("lifecycle.json")).unwrap())
            .unwrap();
    assert_eq!(control["desired_running"], false);
    assert_eq!(control["stop_reason"], "UserStop");
    drop(stop);
    timeout(Duration::from_secs(15), running)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    model.abort();
}

/// SDV: A durable stop committed during initialization wins before storage opens.
#[tokio::test]
async fn sdv_startup_rechecks_durable_stop_after_an_earlier_read() {
    let directory = tempfile::tempdir().unwrap();
    let control = directory.path().join("host-control.json");
    // Model the launcher's earlier check, before the user commits stop.
    assert!(!control.exists());
    std::fs::write(
        &control,
        br#"{"format_version":1,"revision":1,"desired_running":false,"endpoint":null}"#,
    )
    .unwrap();
    let error = match LocalService::open(directory.path(), loopback(), TOKEN).await {
        Ok(_) => panic!("the stopped host must not open storage"),
        Err(error) => error,
    };
    assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
    assert!(!directory.path().join("db/codeagent.sqlite").exists());
    // The failed startup released its owner lock.
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(directory.path().join("service.lock"))
        .unwrap();
    file.try_lock().unwrap();
}

async fn subscribe(
    address: std::net::SocketAddr,
    workspace: &str,
    extra: &str,
) -> BufReader<TcpStream> {
    let mut socket = TcpStream::connect(address).await.unwrap();
    socket.write_all(format!("GET /api/v2/event?workspace={workspace} HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {TOKEN}\r\n{extra}\r\n").as_bytes()).await.unwrap();
    let mut reader = BufReader::new(socket);
    let mut status = String::new();
    timeout(Duration::from_secs(5), reader.read_line(&mut status))
        .await
        .unwrap()
        .unwrap();
    assert!(status.starts_with("HTTP/1.1 200"), "{status}");
    loop {
        let mut line = String::new();
        assert!(reader.read_line(&mut line).await.unwrap() > 0);
        if line == "\r\n" {
            break;
        }
    }
    reader
}

async fn verify_media(
    data: &std::path::Path,
    session_id: &str,
    address: SocketAddr,
    headers: &str,
) {
    use codeagent_plugin_session_management::codeagent::session_media::SessionMedia;
    use context_management_contracts::session::session_media::{MediaType, SessionMediaApi};
    let media = SessionMedia::new(data.join(".cac")).unwrap();
    let sid = core_contracts::SessionId::from(session_id.to_owned());
    let content = vec![b'x'; 2 * 1024 * 1024];
    let uri = media
        .to_media(&sid, MediaType::Image, Some("png"), &content)
        .await
        .unwrap();
    let duplicate = media
        .to_media(&sid, MediaType::Image, Some("png"), &content)
        .await
        .unwrap();
    assert_eq!(duplicate.0, uri.0);
    let id = uri.0.rsplit('/').next().unwrap();
    let path = format!("/api/v2/session/{session_id}/media/image/{id}/content");
    assert!(get(address, &path, "").await.starts_with("HTTP/1.1 401"));
    let wrong = path.replace(session_id, "11111111-1111-4111-8111-111111111111");
    assert!(
        get(address, &wrong, headers)
            .await
            .starts_with("HTTP/1.1 404")
    );
    let reply = get(address, &path, headers).await;
    let (head, bytes) = reply.split_once("\r\n\r\n").unwrap();
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    assert!(head.contains("private, no-store"));
    assert_eq!(bytes.len(), content.len());
    assert!(bytes.as_bytes() == content.as_slice());
}

/// SDV: crash fixture preserves exactly one admitted, unconsumed input. Reopening the
/// same data directory twice gives the model one additional call, with the original ID.
#[tokio::test]
async fn sdv_queued_input_is_claimed_once_across_two_host_restarts() {
    let directory = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind(loopback()).await.unwrap();
    let model_address = listener.local_addr().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let model = tokio::spawn({
        let calls = calls.clone();
        async move {
            let router=Router::new().route("/v1/chat/completions",post(move |Json(input):Json<Value>|{
                let calls=calls.clone();
                async move {
                    let text=input["messages"].to_string();
                    if text.contains("recover-queued-probe") && !text.contains("You will generate a short title") && !text.contains("You predict what the user will type next"){
                        calls.fetch_add(1,Ordering::SeqCst);
                    }
                    Json(json!({"choices":[{"message":{"role":"assistant","content":"reply"},"finish_reason":"stop"}],"usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}}))
                }
            }));
            axum::serve(listener, router).await.unwrap();
        }
    });
    for pass in 0..3 {
        let service = LocalService::open(directory.path(), loopback(), TOKEN)
            .await
            .unwrap();
        let db =
            rusqlite::Connection::open(directory.path().join("execution-recovery.db")).unwrap();
        if pass == 0 {
            db.execute_batch(
                "CREATE TABLE fixture AS SELECT * FROM inputs WHERE 0;
              CREATE TRIGGER capture_queued AFTER INSERT ON inputs BEGIN
               INSERT INTO fixture SELECT * FROM inputs WHERE seq=NEW.seq; END;",
            )
            .unwrap();
        }
        let address = service.local_addr().unwrap();
        let gateway = service.artifact_gateway();
        let (stop, stopped) = oneshot::channel::<()>();
        let provider = LoopbackModelProvider::new(model_address, "fixture", None).unwrap();
        let config = CatalogConfig {
            default: core_contracts::ModelRef {
                provider_id: Some("fixture-provider".into()),
                model_id: "fixture".into(),
            },
            providers: vec![ProviderRegistration {
                id: "fixture-provider".into(),
                name: "fixture".into(),
                models: [("fixture".into(), provider)].into(),
            }],
        };
        let running = tokio::spawn(service.serve_with_model_catalog(config, gateway, async {
            let _ = stopped.await;
        }));
        let headers =
            format!("Authorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\n");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(25);
        wait_ready(address, &headers, deadline).await;
        if pass == 0 {
            let body=json!({"execution_mode":"shared","prompt":"accept-probe","cwd":workspace.path(),"model":["fixture-provider","fixture"],"allowed_tools":[],"disallowed_tools":[],"replay_user_messages":false}).to_string();
            let accepted = request(address, "POST", PATH, &headers, &body).await;
            assert!(accepted.starts_with("HTTP/1.1 202"), "{accepted}");
            let receipt: Value =
                serde_json::from_str(accepted.split_once("\r\n\r\n").unwrap().1).unwrap();
            let path = format!(
                "{PATH}/{}/{}",
                receipt["session_id"].as_str().unwrap(),
                receipt["submission_id"].as_str().unwrap()
            );
            let result = get(address, &path, &headers).await;
            assert!(result.starts_with("HTTP/1.1 200"), "{result}");
            db.execute_batch("DROP TRIGGER capture_queued;
                INSERT INTO inputs (session,submission,attempt,boot,phase,workspace,payload,delivered)
                SELECT session,'queued-fixture',1,boot,'queued',workspace,CAST(replace(CAST(payload AS TEXT),'accept-probe','recover-queued-probe') AS BLOB),1
                FROM fixture WHERE payload IS NOT NULL LIMIT 1;
                CREATE TABLE interrupted AS SELECT session, 'steer-test' AS submission, workspace,
                CAST(json_set(replace(CAST(payload AS TEXT),'accept-probe','recovered-steer'), '$.steer',json('true')) AS BLOB) AS payload
                FROM fixture WHERE payload IS NOT NULL LIMIT 1;
                INSERT INTO interrupted SELECT session, 'task-notice-v1-'||lower(hex(zeroblob(32))), workspace,
                    CAST(replace(CAST(payload AS TEXT),'recovered-steer','recovered-notice') AS BLOB) FROM interrupted;
                INSERT INTO inputs (session,submission,attempt,boot,phase,workspace,payload,delivered)
                SELECT session,submission,1,'prior-owner','consumed',workspace,payload,1 FROM interrupted;
                DROP TABLE fixture;").unwrap();
            assert_eq!(
                db.query_row(
                    "SELECT count(*) FROM inputs WHERE phase='queued'",
                    [],
                    |r| r.get::<_, u64>(0)
                )
                .unwrap(),
                1
            );
        } else {
            loop {
                let (phase, attempt): (String, u64) = db
                    .query_row(
                        "SELECT phase,attempt FROM inputs WHERE submission='queued-fixture'",
                        [],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .unwrap();
                if phase == "finished" {
                    assert_eq!(attempt, 2);
                    break;
                }
                assert!(
                    phase != "needs_review" && tokio::time::Instant::now() < deadline,
                    "pass {pass}: {phase} attempt {attempt}"
                );
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            let sid: String = db
                .query_row("SELECT session FROM interrupted LIMIT 1", [], |r| r.get(0))
                .unwrap();
            let settled: i64 = db
                .query_row(
                    "SELECT count(*) FROM inputs WHERE submission IN
                (SELECT submission FROM interrupted) AND phase='finished' AND payload IS NULL",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(settled, 2, "unapplied or unconfirmed steer on pass {pass}");
            let query: String = workspace
                .path()
                .to_string_lossy()
                .as_bytes()
                .iter()
                .map(|byte| format!("%{byte:02X}"))
                .collect();
            let history = get(
                address,
                &format!("/api/v2/session/{sid}/message?directory={query}"),
                &headers,
            )
            .await;
            assert_eq!(history.matches("recovered-steer").count(), 1, "{history}");
            if pass == 1 {
                // Crash after the session commit but before the input journal acknowledgement.
                db.execute_batch(
                    "UPDATE inputs SET phase='consumed',boot='prior-owner',
                 payload=(SELECT payload FROM interrupted WHERE submission=inputs.submission)
                 WHERE submission IN (SELECT submission FROM interrupted)",
                )
                .unwrap();
            }
            assert_eq!(calls.load(Ordering::SeqCst), 1);
        }
        drop(db);
        stop.send(()).unwrap();
        timeout(Duration::from_secs(20), running)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }
    model.abort();
}
