//! Product update notices through the shipped non-interactive command line.

use axum::{
    Json, Router,
    extract::{OriginalUri, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::{Value, json};
use std::{
    net::SocketAddr,
    process::Output,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{net::TcpListener, process::Command, task::JoinHandle};
use updates_and_operations_contracts::wire::{
    CHECK_PATH, CHECK_VERSION_ACCESS_PATH, DOWNLOAD_PATH, FEATURE, INSTALL_PATH,
};

const TOKEN: &str = "product-update-cli-fixture";
const STATUS: &str = "/api/v1/status";
const MAINTENANCE: &str = "/api/v1/admin/maintenance";
const MAINTENANCE_EXIT: &str = "/api/v1/admin/maintenance/exit";
const LOGOUT: &str = "/api/v1/auth/logout";
const EMERGENCY_REVOKE: &str = "/api/v1/plugins/fixture/emergency-revoke";

#[tokio::test]
async fn ordinary_command_checks_before_dispatch_and_keeps_stdout_as_json() {
    let fixture = Fixture::start(Check::Reply(offer("4.0.0", false)), true).await;
    let output = fixture.cli(None, &["server", "status"]).await;
    assert_status(&output);
    let notice = String::from_utf8(output.stderr).unwrap();
    assert!(notice.contains("有新版本 4.0.0 可用"), "{notice}");
    assert!(notice.contains("codeagent-client update"), "{notice}");
    assert_eq!(
        fixture.calls(),
        [CHECK_VERSION_ACCESS_PATH, CHECK_PATH, STATUS]
    );
}

#[tokio::test]
async fn explicit_denial_exits_zero_before_business_or_install_and_prints_the_cores_rollback() {
    let fixture = Fixture::start_with_access(
        Check::Reply(offer("4.0.0", false)),
        Check::Reply(denial(true)),
        true,
    )
    .await;
    for args in [
        &["server", "status"][..],
        &["--disable-update", "server", "status"],
        &["maintenance", "status"],
        &["install", "fixture-download"],
    ] {
        let output = fixture.cli(None, args).await;
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        let text = String::from_utf8(output.stderr).unwrap();
        assert!(
            text.contains("当前版本 3.9.0 不在您的灰度授权范围内"),
            "{text}"
        );
        assert!(text.contains("可回退到版本 3.2.0"), "{text}");
        assert!(
            text.contains("https://example.invalid/rollback.zip"),
            "{text}"
        );
    }
    assert_eq!(fixture.calls(), [CHECK_VERSION_ACCESS_PATH; 4]);
}

#[tokio::test]
async fn old_denial_payload_blocks_with_generic_guidance_and_keeps_recovery_commands_available() {
    let fixture = Fixture::start_with_access(
        Check::Reply(offer("3.2.0", true)),
        Check::Reply(denial(false)),
        true,
    )
    .await;
    let blocked = fixture.cli(None, &["server", "status"]).await;
    assert_eq!(blocked.status.code(), Some(0), "{blocked:?}");
    assert!(blocked.stdout.is_empty());
    let guidance = String::from_utf8(blocked.stderr).unwrap();
    assert!(
        guidance.contains("当前版本不在您的灰度授权范围内"),
        "{guidance}"
    );
    assert!(!guidance.contains("下载地址"), "{guidance}");

    let check = fixture.cli(None, &["upgrade", "check"]).await;
    assert!(check.status.success(), "{check:?}");
    assert_eq!(
        serde_json::from_slice::<Value>(&check.stdout).unwrap()["version"],
        "3.2.0"
    );
    let logout = fixture.cli(None, &["credential", "logout"]).await;
    assert!(logout.status.success(), "{logout:?}");
    assert_eq!(
        fixture.calls(),
        [CHECK_VERSION_ACCESS_PATH, CHECK_PATH, CHECK_PATH, LOGOUT]
    );
}

#[tokio::test]
async fn unavailable_or_inconclusive_admission_preserves_the_update_notice_and_business_result() {
    for access in [
        Check::Unavailable,
        Check::Waiting,
        Check::Reply(json!({"code":503,"data":{"allowed":false,"latestPackages":null}})),
        Check::Reply(json!({"code":200,"data":{"allowed":"unknown"}})),
    ] {
        let fixture =
            Fixture::start_with_access(Check::Reply(offer("4.0.0", false)), access, true).await;
        let output = tokio::time::timeout(
            Duration::from_secs(4),
            fixture.cli(None, &["server", "status"]),
        )
        .await
        .expect("a waiting admission check must release the command's startup budget");
        assert_status(&output);
        let notice = String::from_utf8(output.stderr).unwrap();
        assert!(notice.contains("有新版本 4.0.0 可用"), "{notice}");
        assert_eq!(
            fixture.calls(),
            [CHECK_VERSION_ACCESS_PATH, CHECK_PATH, STATUS]
        );
    }
}

#[tokio::test]
async fn force_only_preflight_preserves_mandatory_and_deadline_notices() {
    let mut background = offer("1.0.0", true);
    background["backgroundPreparation"] = json!(true);
    for (reply, notice) in [
        (offer("4.0.0", false), None),
        (offer("1.0.0", true), Some("需要更新至 1.0.0")),
        (background, Some("后台正在准备版本 1.0.0")),
        (
            json!({"offer":null,"disabledAt":"2026-12-03T00:00:00Z"}),
            Some("2026-12-03T00:00:00Z 停用"),
        ),
    ] {
        let fixture = Fixture::start(Check::Reply(reply), true).await;
        let output = fixture
            .cli(Some("sdk-cli"), &["--disable-update", "server", "status"])
            .await;
        assert_status(&output);
        match notice {
            Some(expected) => {
                let text = String::from_utf8(output.stderr).unwrap();
                assert!(text.contains(expected), "{text}");
            }
            None => assert!(output.stderr.is_empty()),
        }
        assert_eq!(
            fixture.calls(),
            [
                CHECK_VERSION_ACCESS_PATH.into(),
                format!("{CHECK_PATH}?forceOnly=true"),
                STATUS.into()
            ]
        );
    }
}

#[tokio::test]
async fn backend_outages_and_a_waiting_check_leave_the_command_usable() {
    for reply in [Check::Unavailable, Check::Waiting] {
        let fixture = Fixture::start(reply, true).await;
        let output = tokio::time::timeout(
            Duration::from_secs(4),
            fixture.cli(None, &["server", "status"]),
        )
        .await
        .expect("an implicit check must use a short deadline");
        assert_status(&output);
        assert!(output.stderr.is_empty());
        assert_eq!(
            fixture.calls(),
            [CHECK_VERSION_ACCESS_PATH, CHECK_PATH, STATUS]
        );
    }
}

#[tokio::test]
async fn embedded_entrypoints_older_cores_and_meta_commands_skip_preflight() {
    let fixture = Fixture::start(Check::Reply(offer("4.0.0", false)), true).await;
    for args in [&[][..], &["-h"], &["--help"], &["--version"], &["-v"]] {
        let output = fixture.cli(None, args).await;
        assert!(output.status.success(), "{output:?}");
        assert!(!output.stdout.is_empty());
    }
    for args in [&["rollback"][..], &["up"]] {
        let output = fixture.cli(None, args).await;
        assert!(!output.status.success(), "{output:?}");
    }
    assert!(fixture.calls().is_empty());
    assert_eq!(fixture.state.connections.load(Ordering::SeqCst), 0);
    let status = fixture
        .cli(Some("embedded-host"), &["server", "status"])
        .await;
    assert_status(&status);
    assert!(status.stderr.is_empty());
    assert_eq!(fixture.calls(), [STATUS]);

    let legacy = Fixture::start(Check::Reply(offer("4.0.0", false)), false).await;
    let status = legacy.cli(None, &["server", "status"]).await;
    assert_status(&status);
    assert!(status.stderr.is_empty());
    assert_eq!(legacy.calls(), [STATUS]);
}

#[tokio::test]
async fn update_recovery_bypasses_admission_while_explicit_install_only_checks_admission() {
    let fixture = Fixture::start(Check::Reply(offer("4.0.0", false)), true).await;
    for name in ["update", "upgrade", "--update", "--upgrade"] {
        let output = fixture.cli(None, &[name, "check"]).await;
        assert!(output.status.success(), "{output:?}");
        let returned: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(returned["version"], "4.0.0");
        assert!(output.stderr.is_empty());
    }
    let output = fixture.cli(None, &["install", "fixture-download"]).await;
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty());
    assert_eq!(
        fixture.calls(),
        [
            CHECK_PATH,
            CHECK_PATH,
            CHECK_PATH,
            CHECK_PATH,
            CHECK_VERSION_ACCESS_PATH,
            INSTALL_PATH
        ]
    );
}

#[tokio::test]
async fn an_unsuccessful_install_receipt_returns_nonzero() {
    let fixture = Fixture::start(Check::Reply(offer("4.0.0", false)), true).await;
    fixture.state.install_success.store(false, Ordering::SeqCst);
    let output = fixture.cli(None, &["install", "fixture-download"]).await;
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty());
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("fixture installation failed")
    );
}

#[tokio::test]
async fn legacy_install_rejects_a_receipt_for_another_version() {
    let fixture = Fixture::start(Check::Reply(offer("2.0.0", false)), true).await;
    *fixture.state.install_version.lock().unwrap() = "4.0.0".into();
    let output = fixture.cli(None, &["update", "--force"]).await;
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("does not match the confirmed version")
    );
}

#[tokio::test]
async fn emergency_revocation_bypasses_admission_and_update_checks() {
    let fixture = Fixture::start_with_access(
        Check::Reply(offer("4.0.0", false)),
        Check::Reply(denial(true)),
        true,
    )
    .await;
    let output = fixture
        .cli(
            None,
            &[
                "plugin",
                "emergency-revoke",
                "fixture",
                "1.0.0",
                &"a".repeat(64),
                "--reason",
                "compromised fixture",
                "--confirm",
            ],
        )
        .await;
    assert!(output.status.success(), "{output:?}");
    let receipt: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(receipt["status"], "revoked");
    assert_eq!(fixture.calls(), [EMERGENCY_REVOKE]);
}

#[tokio::test]
async fn launcher_authenticated_operator_command_also_gets_the_notice() {
    let fixture = Fixture::start(Check::Reply(offer("1.0.0", true)), true).await;
    let output = fixture.cli(None, &["maintenance", "status"]).await;
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        json!({"phase":"ready","revision":7})
    );
    let notice = String::from_utf8(output.stderr).unwrap();
    assert!(notice.contains("需要更新至 1.0.0"), "{notice}");
    assert_eq!(
        fixture.calls(),
        [CHECK_VERSION_ACCESS_PATH, CHECK_PATH, MAINTENANCE]
    );
}

#[tokio::test]
async fn maintenance_exit_bypasses_version_admission() {
    let fixture = Fixture::start_with_access(
        Check::Reply(offer("4.0.0", false)),
        Check::Reply(denial(true)),
        true,
    )
    .await;
    let output = fixture
        .cli(None, &["maintenance", "exit", "request", "key"])
        .await;
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("Maintenance confirmation declined")
    );
    assert_eq!(fixture.calls(), [MAINTENANCE, MAINTENANCE_EXIT]);
}

fn assert_status(output: &Output) {
    assert!(output.status.success(), "{output:?}");
    let status: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(status["status"], "ready");
    assert_eq!(status["active_sessions"], 2);
}

fn offer(version: &str, force: bool) -> Value {
    json!({
        "currentVersion":"3.0.0", "offer":null, "disabledAt":null,
        "version":version, "force":force, "download_url":"https://example.invalid/bundle.zip",
    })
}

fn denial(include_rollback: bool) -> Value {
    let mut result = json!({"code":200,"data":{"allowed":false,"latestPackages":null}});
    if include_rollback {
        result["data"]["currentVersion"] = json!("3.9.0");
        result["data"]["rollbackPackage"] = json!({
            "packageVersion":"3.2.0","packageType":"macos-arm64",
            "downloadUrl":"https://example.invalid/rollback.zip","packageName":"rollback.zip",
        });
    }
    result
}

enum Check {
    Reply(Value),
    Unavailable,
    Waiting,
}

impl Check {
    async fn response(&self) -> Response {
        match self {
            Check::Reply(reply) => Json(reply.clone()).into_response(),
            Check::Unavailable => StatusCode::SERVICE_UNAVAILABLE.into_response(),
            Check::Waiting => std::future::pending::<Response>().await,
        }
    }
}

struct StateData {
    check: Check,
    access: Check,
    product_updates: bool,
    install_success: AtomicBool,
    install_version: Mutex<String>,
    calls: Mutex<Vec<String>>,
    connections: AtomicUsize,
}

struct Fixture {
    address: SocketAddr,
    state: Arc<StateData>,
    server: JoinHandle<()>,
}

impl Fixture {
    async fn start(check: Check, product_updates: bool) -> Self {
        Self::start_with_access(
            check,
            Check::Reply(json!({"code":200,"data":{"allowed":true,"latestPackages":null}})),
            product_updates,
        )
        .await
    }

    async fn start_with_access(check: Check, access: Check, product_updates: bool) -> Self {
        let state = Arc::new(StateData {
            check,
            access,
            product_updates,
            install_success: AtomicBool::new(true),
            install_version: Mutex::new("4.0.0".into()),
            calls: Mutex::default(),
            connections: AtomicUsize::new(0),
        });
        let routes = Router::new()
            .route(
                "/api/v1/capabilities",
                get(|State(state): State<Arc<StateData>>| async move {
                    state.connections.fetch_add(1, Ordering::SeqCst);
                    Json(json!({
                        "protocol_version":"codeagent.v1", "transports":["http"],
                        "features":if state.product_updates { vec![FEATURE] } else { vec![] },
                    }))
                }),
            )
            .route(
                CHECK_PATH,
                get(
                    |State(state): State<Arc<StateData>>,
                     OriginalUri(uri): OriginalUri,
                     headers: HeaderMap| async move {
                        state.record(&headers, uri.path_and_query().unwrap().as_str());
                        state.check.response().await
                    },
                ),
            )
            .route(
                CHECK_VERSION_ACCESS_PATH,
                get(
                    |State(state): State<Arc<StateData>>, headers: HeaderMap| async move {
                        state.record(&headers, CHECK_VERSION_ACCESS_PATH);
                        state.access.response().await
                    },
                ),
            )
            .route(
                DOWNLOAD_PATH,
                post(
                    |State(state): State<Arc<StateData>>, headers: HeaderMap| async move {
                        state.record(&headers, DOWNLOAD_PATH);
                        (
                            [(header::CONTENT_TYPE, "text/event-stream")],
                            "data: {\"type\":\"complete\",\"success\":true,\"message\":\"fixture download complete\",\"local_path\":\"fixture-download\"}\n\n",
                        )
                    },
                ),
            )
            .route(
                LOGOUT,
                post(
                    |State(state): State<Arc<StateData>>, headers: HeaderMap| async move {
                        state.record(&headers, LOGOUT);
                        StatusCode::NO_CONTENT
                    },
                ),
            )
            .route(
                EMERGENCY_REVOKE,
                post(
                    |State(state): State<Arc<StateData>>, headers: HeaderMap| async move {
                        state.record(&headers, EMERGENCY_REVOKE);
                        Json(json!({
                            "plugin_id":"fixture", "version":"1.0.0",
                            "package_sha256":"a".repeat(64),
                            "revoked_at_unix_seconds":1, "status":"revoked"
                        }))
                    },
                ),
            )
            .route(
                STATUS,
                get(
                    |State(state): State<Arc<StateData>>, headers: HeaderMap| async move {
                        state.record(&headers, STATUS);
                        Json(json!({"status":"ready","active_sessions":2}))
                    },
                ),
            )
            .route(
                MAINTENANCE,
                get(
                    |State(state): State<Arc<StateData>>, headers: HeaderMap| async move {
                        state.record(&headers, MAINTENANCE);
                        Json(json!({"phase":"ready","revision":7}))
                    },
                ),
            )
            .route(
                MAINTENANCE_EXIT,
                post(
                    |State(state): State<Arc<StateData>>, headers: HeaderMap| async move {
                        state.record(&headers, MAINTENANCE_EXIT);
                        (
                            StatusCode::ACCEPTED,
                            Json(json!({
                            "state":"confirmation_required",
                            "confirmation_token":"a".repeat(64),
                            "expires_in_seconds":30
                            }))
                        )
                    },
                ),
            )
            .route(
                INSTALL_PATH,
                post(
                    |State(state): State<Arc<StateData>>,
                     headers: HeaderMap,
                     Json(body): Json<Value>| async move {
                        state.record(&headers, INSTALL_PATH);
                        assert_eq!(body, json!({"localPath":"fixture-download"}));
                        let installed_version = state.install_version.lock().unwrap().clone();
                        Json(json!({
                            "installed_version":installed_version,
                            "success":state.install_success.load(Ordering::SeqCst),"staged":true,
                            "activated":false,"should_exit":false,
                            "message":if state.install_success.load(Ordering::SeqCst) {
                                "staged"
                            } else {
                                "fixture installation failed"
                            },
                        }))
                    },
                ),
            )
            .with_state(state.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
        Self {
            address,
            state,
            server,
        }
    }

    fn calls(&self) -> Vec<String> {
        self.state.calls.lock().unwrap().clone()
    }

    async fn cli(&self, entrypoint: Option<&str>, args: &[&str]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_codeagent-client"));
        command
            .args(args)
            .env("CODEAGENT_ADDRESS", self.address.to_string())
            .env("CODEAGENT_BEARER_TOKEN", TOKEN)
            .env_remove("CODEAGENT3_ENTRYPOINT");
        if let Some(entrypoint) = entrypoint {
            command.env("CODEAGENT3_ENTRYPOINT", entrypoint);
        }
        command.kill_on_drop(true).output().await.unwrap()
    }
}

impl StateData {
    fn record(&self, headers: &HeaderMap, path: &str) {
        assert_eq!(headers["authorization"], format!("Bearer {TOKEN}"));
        self.calls.lock().unwrap().push(path.into());
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}
