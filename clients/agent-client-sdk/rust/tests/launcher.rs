#![cfg(unix)]

use axum::{Json, Router, http::HeaderMap, routing::post};
use codeagent_sdk::{
    ClientCredentials, EventCallback, LaunchError, LifecycleEvent, LifecycleEventKind,
    ServerOptions, create_code_agent, create_code_agent_server, register_event_cb,
    start_early_spawn, unregister_event_cb,
};
use serde_json::{Value, json};
use std::{
    ffi::OsString,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn shell_options(script: &str) -> ServerOptions {
    let cwd = std::env::current_dir().unwrap();
    let mut options = ServerOptions::new(&cwd, &cwd);
    options.binary_path = Some("/bin/sh".into());
    options.binary_args = vec!["-c".into(), script.into(), "fixture".into()];
    options.timeout_ms = Some(2_000);
    options
}

#[tokio::test]
async fn launches_a_server_using_its_symlink_name() {
    use std::os::unix::{fs::PermissionsExt, fs::symlink};

    let _serial = SERIAL.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let binary = dir.path().join("multicall");
    std::fs::write(
        &binary,
        r#"#!/bin/sh
test "${0##*/}" = codeagent-server || exit 23
echo '{"type":"codeagent.server.ready","base_url":"http://127.0.0.1:1","auth":{"token":"fixture"}}'
exec /bin/sleep 20
"#,
    )
    .unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
    let alias = dir.path().join("codeagent-server");
    symlink(binary, &alias).unwrap();
    let mut options = ServerOptions::new(dir.path(), dir.path());
    options.binary_path = Some(alias);
    let server = create_code_agent_server(options).await.unwrap();
    server.close().await.unwrap();
}

#[tokio::test]
async fn starts_attaches_restarts_and_reaps_a_server_process() {
    let _serial = SERIAL.lock().await;
    let shutdowns = Arc::new(AtomicUsize::new(0));
    let stop_count = shutdowns.clone();
    let app = Router::new()
        .route(
            "/api/v2/auth/validate",
            post(|headers: HeaderMap, Json(body): Json<Value>| async move {
                assert_eq!(headers["authorization"], "Bearer fixture-token");
                assert_eq!(body, json!({"appId": "fixture", "apiKey": "key"}));
                Json(json!({"success": true, "message": "OK"}))
            }),
        )
        .route(
            "/api/v1/server/shutdown",
            post(move |headers: HeaderMap, body: axum::body::Bytes| {
                let stop_count = stop_count.clone();
                async move {
                    assert_eq!(headers["authorization"], "Bearer fixture-token");
                    assert!(body.is_empty());
                    stop_count.fetch_add(1, Ordering::Relaxed);
                    axum::http::StatusCode::NOT_FOUND
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let http = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let mut options = shell_options(
        r#"
        test "$1" = serve && test "$2" = --host && test "$3" = 127.0.0.1 || exit 20
        test "$4" = --port && test "$5" = 0 && test "$6" = --config-dir || exit 21
        test "$7" = "$CODEAGENT3_CONFIG_DIR" && test "$CODEAGENT3_SERVER_CONFIG_ISOLATION" = 1 || exit 22
        printf 'startup log\n{"type":"codeagent.server.ready","base_url":"","auth":{"token":""}}\n%s\n' "$FIXTURE_READY"
        exec /bin/sleep 20
    "#,
    );
    options.env.insert(
        OsString::from("FIXTURE_READY"),
        json!({
            "type": "codeagent.server.ready",
            "base_url": base_url,
            "auth": {"token": "fixture-token", "scheme": "ignored"},
            "version": "test",
        })
        .to_string()
        .into(),
    );
    options.credentials = Some(ClientCredentials {
        app_id: "fixture".into(),
        api_key: "key".into(),
    });

    let attempts = Arc::new(AtomicUsize::new(0));
    let logged = attempts.clone();
    options.on_log = Some(Arc::new(move |level, message| {
        if level == codeagent_sdk::LogLevel::Info
            && message.contains("POST /api/v1/server/shutdown")
        {
            logged.fetch_add(1, Ordering::Relaxed);
        }
    }));
    let agent = create_code_agent(options).await.unwrap();
    let server = agent.server;
    let first_pid = server.ready().pid;
    assert_eq!(server.ready().base_url, base_url);
    assert_eq!(server.ready().version.as_deref(), Some("test"));

    let (events, mut restarted) = tokio::sync::mpsc::unbounded_channel();
    let callback: EventCallback = Arc::new(move |event| {
        if let LifecycleEvent::Restart(handle) = event {
            let _ = events.send(handle.clone());
        }
    });
    let callback = register_event_cb(LifecycleEventKind::Restart, callback);
    let replacement = server.restart().await.unwrap().unwrap();
    unregister_event_cb(LifecycleEventKind::Restart, &callback);
    assert_ne!(replacement.ready().pid, first_pid);
    let callback_handle = restarted.try_recv().unwrap();
    assert_eq!(callback_handle.ready().pid, replacement.ready().pid);
    callback_handle
        .data_client(Some(codeagent_sdk::ClientOverrides {
            app_id: Some("fixture".into()),
            api_key: None,
        }))
        .await
        .unwrap();
    server.client(None).await.unwrap();
    assert!(replacement.restart().await.unwrap().is_none());
    replacement.client(None).await.unwrap();
    replacement.close().await.unwrap();
    replacement.close().await.unwrap();
    assert_eq!(attempts.load(Ordering::Relaxed), 2);
    assert_eq!(shutdowns.load(Ordering::Relaxed), 2);
    http.abort();
}

#[tokio::test]
async fn concurrent_restart_reports_busy_and_close_prevents_replacement() {
    let _serial = SERIAL.lock().await;
    let shutdown_entered = Arc::new(tokio::sync::Notify::new());
    let release_shutdown = Arc::new(tokio::sync::Notify::new());
    let app = Router::new().route(
        "/api/v1/server/shutdown",
        post({
            let entered = shutdown_entered.clone();
            let release = release_shutdown.clone();
            move || {
                let entered = entered.clone();
                let release = release.clone();
                async move {
                    entered.notify_one();
                    release.notified().await;
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let http = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut options = shell_options(r#"printf '%s\n' "$FIXTURE_READY"; exec /bin/sleep 20"#);
    options.env.insert(
        "FIXTURE_READY".into(),
        json!({
            "type":"codeagent.server.ready",
            "base_url":format!("http://{address}"),
            "auth":{"token":"fixture-token"},
        })
        .to_string()
        .into(),
    );
    let server = create_code_agent_server(options).await.unwrap();
    let restart = tokio::spawn({
        let server = server.clone();
        async move { server.restart().await }
    });
    tokio::time::timeout(
        std::time::Duration::from_secs(1),
        shutdown_entered.notified(),
    )
    .await
    .unwrap();
    assert!(matches!(
        server.restart().await,
        Err(LaunchError::RestartInProgress)
    ));
    server.close().await.unwrap();
    release_shutdown.notify_one();
    assert!(restart.await.unwrap().unwrap().is_none());
    http.abort();
}

#[tokio::test]
async fn cancelling_restart_wait_preserves_the_replacement_and_allows_slow_shutdown() {
    use std::time::Duration;

    let _serial = SERIAL.lock().await;
    let entered = Arc::new(tokio::sync::Notify::new());
    let shutdown = entered.clone();
    let app = Router::new().route(
        "/api/v1/server/shutdown",
        post(move || {
            let shutdown = shutdown.clone();
            async move {
                shutdown.notify_one();
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let http = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let directory = tempfile::tempdir().unwrap();
    let marker = directory.path().join("drained");
    let mut options = shell_options(
        r#"
        trap 'sleep 3; printf "drained" > "$DRAINED"; exit 0' TERM
        printf '%s\n' "$FIXTURE_READY"
        while :; do sleep 0.05; done
    "#,
    );
    options
        .env
        .insert("DRAINED".into(), marker.clone().into_os_string());
    options.env.insert(
        "FIXTURE_READY".into(),
        json!({
            "type":"codeagent.server.ready",
            "base_url":format!("http://{address}"),
            "auth":{"token":"fixture-token"},
        })
        .to_string()
        .into(),
    );
    let server = create_code_agent_server(options).await.unwrap();
    let (send, mut events) = tokio::sync::mpsc::unbounded_channel();
    let callback = register_event_cb(
        LifecycleEventKind::Restart,
        Arc::new(move |event| {
            if let LifecycleEvent::Restart(handle) = event {
                let _ = send.send(handle.clone());
            }
        }),
    );
    let restart = tokio::spawn({
        let server = server.clone();
        async move { server.restart().await }
    });
    tokio::time::timeout(Duration::from_secs(2), entered.notified())
        .await
        .unwrap();
    restart.abort();
    assert!(restart.await.err().unwrap().is_cancelled());
    let result = tokio::time::timeout(Duration::from_secs(8), events.recv()).await;
    unregister_event_cb(LifecycleEventKind::Restart, &callback);
    let replacement = result.unwrap().unwrap();
    assert_ne!(server.ready().pid, replacement.ready().pid);
    assert_eq!(std::fs::read_to_string(&marker).unwrap(), "drained");
    std::fs::remove_file(&marker).unwrap();
    replacement.close().await.unwrap();
    tokio::time::timeout(Duration::from_secs(8), async {
        while !marker.is_file() {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    http.abort();
}

#[tokio::test]
async fn returns_diagnostic_tail_for_timeout_and_early_exit() {
    let _serial = SERIAL.lock().await;
    let mut options = shell_options("printf 'timeout detail' >&2; exec /bin/sleep 20");
    options.timeout_ms = Some(100);
    assert!(matches!(
        create_code_agent_server(options).await,
        Err(LaunchError::Timeout { timeout_ms: 100, stderr }) if stderr == "timeout detail"
    ));

    let options = shell_options("printf 'exit detail' >&2; exit 7");
    assert!(matches!(
        create_code_agent_server(options).await,
        Err(LaunchError::EarlyExit { stderr, .. }) if stderr == "exit detail"
    ));
}

#[tokio::test]
async fn reuses_early_spawn_and_reports_unexpected_exit() {
    let _serial = SERIAL.lock().await;
    let (sent, mut events) = tokio::sync::mpsc::unbounded_channel();
    let callback: EventCallback = Arc::new(move |event| {
        if let LifecycleEvent::Kill(payload) = event {
            let _ = sent.send((payload.server.pid, payload.detail.clone()));
        }
    });
    let callback = register_event_cb(LifecycleEventKind::Kill, callback);
    let marker = std::env::temp_dir().join(format!("codeagent-sdk-early-{}", std::process::id()));
    let _ = std::fs::remove_file(&marker);
    let mut options = shell_options(
        r#"
        printf '%s' "$$" > "$MARKER"
        printf '%s\n' '{"type":"codeagent.server.ready","base_url":"http://127.0.0.1:1","auth":{"token":"test"}}'
        exec /bin/sleep 0.2
    "#,
    );
    options
        .env
        .insert("MARKER".into(), marker.as_os_str().into());
    start_early_spawn(options.clone());
    let early_pid = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            if let Ok(contents) = std::fs::read_to_string(&marker)
                && let Ok(pid) = contents.parse::<u32>()
            {
                break pid;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    let server = create_code_agent_server(options).await.unwrap();
    assert_eq!(server.ready().pid, early_pid);
    let (pid, reason) = tokio::time::timeout(std::time::Duration::from_secs(2), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(pid, early_pid);
    assert!(reason.starts_with("reason=process_exit; exit code=0;"));
    unregister_event_cb(LifecycleEventKind::Kill, &callback);
    server.close().await.unwrap();
    std::fs::remove_file(marker).unwrap();
}

#[tokio::test]
async fn exit_hook_fixture() {
    let (Some(mode), Some(marker)) = (
        std::env::var_os("CODEAGENT_EXIT_FIXTURE_MODE"),
        std::env::var_os("CODEAGENT_EXIT_FIXTURE_MARKER"),
    ) else {
        return;
    };
    let mut options = shell_options(
        r#"
        printf '%s' "$$" > "$MARKER"
        printf '%s\n' '{"type":"codeagent.server.ready","base_url":"http://127.0.0.1:1","auth":{"token":"test"}}'
        exec /bin/sleep 20
    "#,
    );
    options.env.insert("MARKER".into(), marker.clone());
    if mode == "early" {
        start_early_spawn(options);
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while std::fs::read_to_string(&marker)
                .ok()
                .and_then(|text| text.parse::<u32>().ok())
                .is_none()
            {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
    } else {
        let server = create_code_agent_server(options).await.unwrap();
        assert!(server.ready().pid > 0);
        // Exercise the exit hook even when ordinary Rust destructors do not run.
        std::mem::forget(server);
    }
    std::process::exit(0);
}

#[test]
fn normal_parent_exit_reaps_owned_and_unclaimed_early_children() {
    let fixture = std::env::current_exe().unwrap();
    for mode in ["owned", "early"] {
        let marker =
            std::env::temp_dir().join(format!("codeagent-sdk-exit-{}-{mode}", std::process::id()));
        if marker.exists() {
            std::fs::remove_file(&marker).unwrap();
        }
        let output = std::process::Command::new(&fixture)
            .args(["--exact", "exit_hook_fixture"])
            .env("CODEAGENT_EXIT_FIXTURE_MODE", mode)
            .env("CODEAGENT_EXIT_FIXTURE_MARKER", &marker)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "fixture failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let pid: libc::pid_t = std::fs::read_to_string(&marker).unwrap().parse().unwrap();
        std::fs::remove_file(marker).unwrap();
        // Signal zero checks for existence without changing process state.
        assert_eq!(
            unsafe { libc::kill(pid, 0) },
            -1,
            "{mode}: child {pid} survived"
        );
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::ESRCH)
        );
    }
}

#[tokio::test]
async fn ignores_ready_frames_from_a_different_host_or_port() {
    let _serial = SERIAL.lock().await;
    let mut options = shell_options(
        r#"
        printf '%s\n' '{"type":"codeagent.server.ready","base_url":"http://192.0.2.1:31415","auth":{"token":"other-host"}}'
        printf '%s\n' '{"type":"codeagent.server.ready","base_url":"http://127.0.0.1:31416","auth":{"token":"other-port"}}'
        printf '%s\n' '{"type":"codeagent.server.ready","base_url":"http://127.0.0.1:31415","auth":{"token":"fixture"}}'
        exec /bin/sleep 20
    "#,
    );
    options.port = 31415;
    options.process_monitoring_enabled = false;
    let server = create_code_agent_server(options).await.unwrap();
    assert_eq!(server.ready().base_url, "http://127.0.0.1:31415");
    assert_eq!(server.ready().token, "fixture");
    drop(server);
}

#[tokio::test]
async fn ready_accepts_legacy_and_unknown_auth_schemes() {
    let _serial = SERIAL.lock().await;
    for scheme in [None, Some(""), Some("bearer"), Some("oauth")] {
        let mut options = shell_options(r#"printf '%s\n' "$FIXTURE_READY"; exec /bin/sleep 20"#);
        let mut auth = json!({"token": "test-token"});
        if let Some(scheme) = scheme {
            auth["scheme"] = json!(scheme);
        }
        options.env.insert(
            "FIXTURE_READY".into(),
            json!({
                "type": "codeagent.server.ready", "base_url": "http://127.0.0.1:1", "auth": auth
            })
            .to_string()
            .into(),
        );
        let warnings = Arc::new(std::sync::Mutex::new(Vec::new()));
        let logged = warnings.clone();
        options.on_log = Some(Arc::new(move |level, message| {
            if level == codeagent_sdk::LogLevel::Warn && message.contains("auth scheme") {
                logged.lock().unwrap().push(message.to_owned());
            }
        }));
        let server = create_code_agent_server(options).await.unwrap();
        assert_eq!(server.ready().token, "test-token");
        server.close().await.unwrap();
        let warnings = warnings.lock().unwrap();
        assert_eq!(warnings.len(), usize::from(scheme == Some("oauth")));
        if let Some(message) = warnings.first() {
            assert!(message.contains("oauth"));
        }
    }
}

#[tokio::test]
async fn child_stderr_is_drained_and_forwarded_only_on_request() {
    const FIXTURE_MODE: &str = "CODEAGENT_TEST_CHILD_STDERR_MODE";
    if let Ok(mode) = std::env::var(FIXTURE_MODE) {
        let directory = tempfile::tempdir().unwrap();
        let mut options = shell_options(
            r#"
            echo "$$" > "$MARKERS/pid.tmp" && mv "$MARKERS/pid.tmp" "$MARKERS/pid"
            printf '\036KERNEL\036kernel-notice\n' >&2
            echo '{"type":"codeagent.server.ready","base_url":"http://127.0.0.1:1","auth":{"token":"fixture"}}'
            while [ ! -f "$MARKERS/go" ]; do sleep 0.01; done
            printf 'child-log-after-ready\n' >&2
            dd if=/dev/zero bs=4096 count=128 >&2 2>/dev/null
            touch "$MARKERS/done"
            exec /bin/sleep 20
        "#,
        );
        options
            .env
            .insert("MARKERS".into(), directory.path().into());
        if mode == "forward" {
            options = options.with_forward_stderr(true);
        }
        let early_pid = if mode == "early-forward" {
            start_early_spawn(options.clone().with_forward_stderr(true));
            Some(
                tokio::time::timeout(std::time::Duration::from_secs(2), async {
                    loop {
                        if let Ok(pid) = std::fs::read_to_string(directory.path().join("pid")) {
                            break pid.trim().parse::<u32>().unwrap();
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                    }
                })
                .await
                .unwrap(),
            )
        } else {
            None
        };
        let server = create_code_agent_server(options).await.unwrap();
        assert_ne!(
            early_pid,
            Some(server.ready().pid),
            "reused a noisy prelaunch"
        );
        std::fs::write(directory.path().join("go"), []).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !directory.path().join("done").exists() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        server.close().await.unwrap();
        return;
    }
    for mode in ["default", "forward", "early-forward"] {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "child_stderr_is_drained_and_forwarded_only_on_request",
            ])
            .env(FIXTURE_MODE, mode)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&output.stdout)
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(stderr.contains("child-log-after-ready"), mode == "forward");
        if mode != "early-forward" {
            assert_eq!(stderr.contains("kernel-notice"), mode == "forward");
        }
    }
}
