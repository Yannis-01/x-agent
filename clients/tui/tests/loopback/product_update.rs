use super::Terminal;
use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::State,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::{
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    net::TcpListener,
    sync::Notify,
    task::JoinHandle,
    time::{sleep, timeout},
};

const TARGET: &str = "2.0.0";
const CANDIDATE_URL: &str = "https://example.invalid/product.zip?credential=fixture";
const ROLLBACK_URL: &str = "https://example.invalid/authorized.zip";

#[derive(Clone, Copy)]
enum Offer {
    Optional,
    OptionalAfterWithdrawal,
    Forced,
    Background,
    SilentFailure,
    Withdrawn,
    Undetermined,
}

#[derive(Clone, Copy)]
enum Access {
    Allowed,
    Denied,
    Unavailable,
}

struct Catalog {
    offer: Mutex<Offer>,
    access: Mutex<Access>,
    confirmed_apply: bool,
    offer_id: Mutex<String>,
    version: Mutex<String>,
    staged_version: Mutex<Option<String>>,
    staged_commit_id: Mutex<Option<String>>,
    staged_sha256: Mutex<Option<String>>,
    snapshots: AtomicUsize,
    stream_requests: AtomicUsize,
    close_first_stream: AtomicBool,
    downloads: Mutex<Vec<Value>>,
    installs: AtomicUsize,
    applications: Mutex<Vec<Value>>,
    fail_downloads: usize,
    fail_installs: usize,
    restart_after_install: AtomicBool,
    hold_apply: AtomicBool,
    prepare_without_receipt: AtomicBool,
    held_download: Notify,
    release_download: Notify,
    hold_access: AtomicBool,
    hold_check: AtomicBool,
    release_check: Notify,
    access_waiting: Notify,
    release_access: Notify,
}

#[tokio::test]
async fn mandatory_update_blocks_session_entry_and_retries_download_and_install_failures() {
    let (address, catalog, server) = serve(Offer::Forced, 1, 1).await;
    let mut terminal = Terminal::start(address, "fixture");
    terminal.read("版本更新提醒").await;
    assert!(terminal.read("需要更新至").await.contains(TARGET));
    terminal.send("不能发到会话");
    terminal.read("请选择").await;
    assert_eq!(catalog.snapshots.load(Ordering::SeqCst), 0);
    assert!(catalog.downloads.lock().unwrap().is_empty());

    terminal.send("1");
    timeout(Duration::from_secs(5), catalog.held_download.notified())
        .await
        .unwrap();
    terminal.send("2");
    sleep(Duration::from_millis(100)).await;
    catalog.release_download.notify_one();
    terminal.read("fixture download failed").await;
    terminal.read("重试").await;
    assert_eq!(catalog.installs.load(Ordering::SeqCst), 0);

    terminal.send("1");
    terminal.read("已下载 50%").await;
    terminal.read("正在安装").await;
    terminal.read("fixture installation failed").await;
    terminal.read("重试").await;
    terminal.send("");
    terminal.read("fixture installation complete").await;
    assert_eq!(exit_code(&mut terminal).await, 0);
    assert_eq!(catalog.snapshots.load(Ordering::SeqCst), 0);
    assert_eq!(catalog.installs.load(Ordering::SeqCst), 2);
    let downloads = catalog.downloads.lock().unwrap();
    assert_eq!(downloads.len(), 3);
    assert_eq!(downloads[0]["url"], CANDIDATE_URL);
    assert_eq!(downloads[0]["sha256"], "a".repeat(64));
    server.abort();
}

#[tokio::test]
async fn exhausted_silent_updates_offer_only_update_or_exit() {
    let (address, catalog, server) = serve(Offer::SilentFailure, 0, 0).await;
    let mut terminal = Terminal::start(address, "fixture");
    terminal.read("版本更新提醒").await;
    terminal.read("后台更新已停止重试").await;
    terminal.send("1");
    terminal.read("更新失败。当前没有可安装的更新").await;
    terminal.read("退出应用").await;
    terminal.send("\u{1b}");
    assert_eq!(exit_code(&mut terminal).await, 1);
    assert_eq!(catalog.snapshots.load(Ordering::SeqCst), 0);
    assert!(catalog.downloads.lock().unwrap().is_empty());
    server.abort();
}

#[tokio::test]
async fn confirmed_withdrawal_releases_a_modal_that_ambiguous_checks_preserve() {
    let (address, catalog, server) = serve(Offer::Forced, 0, 0).await;
    let mut terminal = Terminal::start(address, "fixture");
    terminal.read("请选择").await;
    for offer in [Offer::Undetermined, Offer::Optional] {
        *catalog.offer.lock().unwrap() = offer;
        terminal.send("1");
        terminal.read("无法确认强制更新状态").await;
        assert!(terminal.read("请选择").await.contains("退出应用"));
        assert_eq!(catalog.snapshots.load(Ordering::SeqCst), 0);
    }

    *catalog.offer.lock().unwrap() = Offer::OptionalAfterWithdrawal;
    *catalog.version.lock().unwrap() = "3.0.0".into();
    terminal.send("/update check");
    terminal.read("强制更新要求已解除").await;
    assert!(terminal.read("可更新至").await.contains("3.0.0"));
    terminal.read("已订阅").await;
    assert!(catalog.downloads.lock().unwrap().is_empty());
    assert!(catalog.applications.lock().unwrap().is_empty());
    terminal.send("/quit");
    assert_eq!(exit_code(&mut terminal).await, 0);
    server.abort();
}

#[tokio::test]
async fn unrelated_or_matching_staged_build_resolves_the_forced_dialog_correctly() {
    let matching_sha = "a".repeat(64);
    for (staged, staged_sha256, expected, exit) in [
        ("4.0.0", "unrelated", "无法确认强制更新状态", 1),
        (TARGET, "wrong", "无法确认强制更新状态", 1),
        (TARGET, matching_sha.as_str(), "fixture subscribed", 0),
    ] {
        let (address, catalog, server) = serve(Offer::Forced, 0, 0).await;
        let mut terminal = Terminal::start(address, "fixture");
        terminal.read("请选择").await;
        *catalog.offer.lock().unwrap() = Offer::Undetermined;
        *catalog.staged_version.lock().unwrap() = Some(staged.into());
        *catalog.staged_sha256.lock().unwrap() = Some(staged_sha256.into());
        terminal.send("1");
        if exit == 0 {
            assert_eq!(exit_code(&mut terminal).await, exit);
        } else {
            terminal.read(expected).await;
            assert!(terminal.read("请选择").await.contains("退出应用"));
            terminal.send("/quit");
            assert_eq!(exit_code(&mut terminal).await, exit);
        }
        assert!(catalog.downloads.lock().unwrap().is_empty());
        assert!(catalog.applications.lock().unwrap().is_empty());
        server.abort();
    }
}

#[tokio::test]
async fn background_preparation_does_not_dismiss_an_open_forced_dialog() {
    let (address, catalog, server) = serve(Offer::Forced, 1, 0).await;
    let mut terminal = Terminal::start(address, "fixture");
    terminal.read("请选择").await;
    *catalog.offer.lock().unwrap() = Offer::Background;
    terminal.send("1");
    catalog.release_download.notify_one();
    terminal.read("fixture download failed").await;
    assert!(terminal.read("请选择").await.contains("退出应用"));
    assert_eq!(catalog.downloads.lock().unwrap().len(), 1);
    terminal.send("/quit");
    assert_eq!(exit_code(&mut terminal).await, 1);
    server.abort();
}

#[tokio::test]
async fn startup_update_check_still_allows_quit() {
    let (address, catalog, server) = serve(Offer::Optional, 0, 0).await;
    catalog.hold_check.store(true, Ordering::SeqCst);
    let mut terminal = Terminal::start(address, "fixture");
    terminal.read("正在检查更新").await;
    terminal.send("/quit");
    assert_eq!(exit_code(&mut terminal).await, 0);
    server.abort();
}

#[tokio::test]
async fn forced_recheck_does_not_consume_quit() {
    let (address, catalog, server) = serve(Offer::Forced, 0, 0).await;
    let mut terminal = Terminal::start(address, "fixture");
    terminal.read("请选择").await;
    catalog.hold_check.store(true, Ordering::SeqCst);
    terminal.send("/update check");
    terminal.send("/quit");
    assert_eq!(exit_code(&mut terminal).await, 1);
    server.abort();
}

#[tokio::test]
async fn readonly_recheck_closes_the_dialog_after_the_target_is_staged() {
    let (address, catalog, server) = serve(Offer::Forced, 0, 0).await;
    let mut terminal = Terminal::start(address, "fixture");
    terminal.read("请选择").await;
    *catalog.offer.lock().unwrap() = Offer::Undetermined;
    *catalog.staged_version.lock().unwrap() = Some(TARGET.into());
    *catalog.staged_sha256.lock().unwrap() = Some("a".repeat(64));
    terminal.send("/update check");
    terminal.read("版本 2.0.0 已暂存").await;
    terminal.send("/help");
    terminal.read("输入文字以提交").await;
    terminal.send("/quit");
    assert_eq!(exit_code(&mut terminal).await, 0);
    server.abort();
}

#[tokio::test]
async fn cancelling_an_optional_update_during_a_recheck_returns_to_the_session() {
    let (address, catalog, server) = serve(Offer::Optional, 0, 0).await;
    let mut terminal = Terminal::start(address, "fixture");
    terminal.read("已订阅").await;
    terminal.send("/update");
    terminal.read("请选择").await;
    catalog.hold_check.store(true, Ordering::SeqCst);
    terminal.send("/update check");
    terminal.send("2");
    terminal.read("已取消更新").await;
    terminal.send("/help");
    terminal.read("输入文字以提交").await;
    terminal.send("/quit");
    assert_eq!(exit_code(&mut terminal).await, 0);
    server.abort();
}

#[tokio::test]
async fn declining_a_forced_update_during_a_recheck_still_exits() {
    let (address, catalog, server) = serve(Offer::Forced, 0, 0).await;
    let mut terminal = Terminal::start(address, "fixture");
    terminal.read("请选择").await;
    catalog.hold_check.store(true, Ordering::SeqCst);
    terminal.send("/update check");
    terminal.send("2");
    assert_eq!(exit_code(&mut terminal).await, 1);
    server.abort();
}

#[tokio::test]
async fn confirming_another_optional_target_installs_despite_an_existing_stage() {
    let (address, catalog, server) = serve(Offer::Optional, 0, 0).await;
    *catalog.staged_version.lock().unwrap() = Some("2.0.0".into());
    *catalog.version.lock().unwrap() = "3.0.0".into();
    let mut terminal = Terminal::start(address, "fixture");
    terminal.read("已订阅").await;
    terminal.send("/update");
    assert!(terminal.read("可更新至").await.contains("3.0.0"));
    terminal.send("1");
    terminal.read("fixture installation complete").await;
    assert_eq!(catalog.installs.load(Ordering::SeqCst), 1);
    terminal.send("/quit");
    assert_eq!(exit_code(&mut terminal).await, 0);
    server.abort();
}

#[tokio::test]
async fn revoked_apply_receipt_rechecks_and_resumes_the_session() {
    let (address, catalog, server) = serve_with_apply(Offer::Forced, 0, 0, true).await;
    catalog.hold_apply.store(true, Ordering::SeqCst);
    let mut terminal = Terminal::start(address, "fixture");
    terminal.read("请选择").await;
    terminal.send("1");
    timeout(Duration::from_secs(5), catalog.held_download.notified())
        .await
        .unwrap();
    *catalog.offer.lock().unwrap() = Offer::Withdrawn;
    catalog.release_download.notify_one();

    terminal.read("强制更新要求已解除").await;
    terminal.read("已订阅").await;
    assert_eq!(catalog.applications.lock().unwrap().len(), 1);
    terminal.send("/quit");
    assert_eq!(exit_code(&mut terminal).await, 0);
    server.abort();
}

#[tokio::test]
async fn changed_apply_receipt_requires_a_fresh_confirmation() {
    let (address, catalog, server) = serve_with_apply(Offer::Forced, 0, 0, true).await;
    catalog.hold_apply.store(true, Ordering::SeqCst);
    let mut terminal = Terminal::start(address, "fixture");
    terminal.read("请选择").await;
    terminal.send("1");
    timeout(Duration::from_secs(5), catalog.held_download.notified())
        .await
        .unwrap();
    *catalog.offer_id.lock().unwrap() = "e".repeat(64);
    catalog.hold_apply.store(false, Ordering::SeqCst);
    catalog.release_download.notify_one();

    terminal.read("更新目标已变化").await;
    assert!(terminal.read("需要更新至").await.contains(TARGET));
    terminal.read("请选择").await;
    assert_eq!(catalog.applications.lock().unwrap().len(), 1);
    terminal.send("1");
    terminal.read("fixture application complete").await;
    assert_eq!(exit_code(&mut terminal).await, 0);
    assert_eq!(
        catalog.applications.lock().unwrap().as_slice(),
        &[
            json!({"offerId": "f".repeat(64)}),
            json!({"offerId": "e".repeat(64)})
        ]
    );
    server.abort();
}

#[tokio::test]
async fn a_new_offer_id_requires_confirmation_before_transferring_the_same_version() {
    let (address, catalog, server) = serve_with_apply(Offer::Forced, 0, 0, true).await;
    let mut terminal = Terminal::start(address, "fixture");
    terminal.read("请选择").await;
    *catalog.offer_id.lock().unwrap() = "e".repeat(64);
    terminal.send("1");
    terminal.read("更新目标已变化").await;
    terminal.read("请选择").await;
    assert!(catalog.applications.lock().unwrap().is_empty());
    terminal.send("1");
    terminal.read("fixture application complete").await;
    assert_eq!(exit_code(&mut terminal).await, 0);
    assert_eq!(
        catalog.applications.lock().unwrap().as_slice(),
        &[json!({"offerId": "e".repeat(64)})]
    );
    server.abort();
}

#[tokio::test]
async fn background_preparation_allows_entering_the_session_without_a_confirmation() {
    let (address, catalog, server) = serve(Offer::Background, 0, 0).await;
    let mut terminal = Terminal::start(address, "fixture");

    terminal.read("已订阅").await;
    assert_eq!(catalog.snapshots.load(Ordering::SeqCst), 1);
    terminal.send("/update check");
    assert!(terminal.read("后台正在准备版本").await.contains(TARGET));
    terminal.send("/quit");
    assert_eq!(exit_code(&mut terminal).await, 0);
    assert!(catalog.downloads.lock().unwrap().is_empty());
    assert!(catalog.applications.lock().unwrap().is_empty());
    server.abort();
}

#[tokio::test]
async fn ordinary_update_can_be_cancelled_and_changed_offer_needs_new_confirmation() {
    let (address, catalog, server) = serve(Offer::Optional, 0, 0).await;
    let mut terminal = Terminal::start(address, "fixture");
    terminal.read("已订阅").await;
    terminal.send("/update");
    assert!(terminal.read("可更新至").await.contains(TARGET));
    terminal.send("2");
    terminal.read("已取消更新").await;
    assert!(catalog.downloads.lock().unwrap().is_empty());

    terminal.send("/update");
    assert!(terminal.read("可更新至").await.contains(TARGET));
    *catalog.version.lock().unwrap() = "3.0.0".into();
    terminal.send("1");
    terminal.read("更新目标已变化").await;
    assert!(terminal.read("可更新至").await.contains("3.0.0"));
    assert!(catalog.downloads.lock().unwrap().is_empty());
    terminal.send("1");
    terminal.read("fixture installation complete").await;
    terminal.send("/quit");
    assert_eq!(exit_code(&mut terminal).await, 0);
    assert_eq!(catalog.installs.load(Ordering::SeqCst), 1);
    server.abort();
}

#[tokio::test]
async fn explicit_optional_apply_skips_confirmation_and_exits_on_the_restart_receipt() {
    let (address, catalog, server) = serve(Offer::Optional, 0, 0).await;
    catalog.restart_after_install.store(true, Ordering::SeqCst);
    let mut terminal = Terminal::start(address, "fixture");
    terminal.read("已订阅").await;
    terminal.send("/update --force");
    terminal.read("fixture installation complete").await;
    assert_eq!(exit_code(&mut terminal).await, 0);
    assert_eq!(catalog.downloads.lock().unwrap().len(), 1);
    assert_eq!(catalog.installs.load(Ordering::SeqCst), 1);
    server.abort();
}

#[tokio::test]
async fn direct_apply_passes_the_offer_id_and_uses_the_streamed_restart_receipt() {
    let (address, catalog, server) = serve_with_apply(Offer::Optional, 0, 0, true).await;
    catalog.restart_after_install.store(true, Ordering::SeqCst);
    let mut terminal = Terminal::start(address, "fixture");
    terminal.read("已订阅").await;
    terminal.send("/update apply");
    assert!(terminal.read("正在准备版本").await.contains(TARGET));
    terminal.read("已下载 50%").await;
    terminal.read("fixture application complete").await;
    assert_eq!(exit_code(&mut terminal).await, 0);
    assert!(catalog.downloads.lock().unwrap().is_empty());
    assert_eq!(catalog.installs.load(Ordering::SeqCst), 0);
    assert_eq!(
        catalog.applications.lock().unwrap().as_slice(),
        &[json!({"offerId": "f".repeat(64)})]
    );
    server.abort();
}

#[tokio::test]
async fn direct_apply_updates_the_staged_status_without_another_catalog_check() {
    let (address, catalog, server) = serve_with_apply(Offer::Optional, 0, 0, true).await;
    let mut terminal = Terminal::start(address, "fixture");
    terminal.read("已订阅").await;
    terminal.send("/update apply");
    terminal.read("fixture application complete").await;
    terminal.send("/status");
    assert!(terminal.read("版本 2.0.0 已暂存").await.contains("2.0.0"));
    assert_eq!(catalog.applications.lock().unwrap().len(), 1);
    terminal.send("/quit");
    assert_eq!(exit_code(&mut terminal).await, 0);
    server.abort();
}

#[tokio::test]
async fn prepare_without_a_receipt_refreshes_staged_status_from_the_service() {
    let (address, catalog, server) = serve_with_apply(Offer::Optional, 0, 0, true).await;
    catalog
        .prepare_without_receipt
        .store(true, Ordering::SeqCst);
    *catalog.version.lock().unwrap() = "3.0.0".into();
    let mut terminal = Terminal::start(address, "fixture");
    terminal.read("已订阅").await;
    terminal.send("/update prepare");
    terminal.read("fixture prepare complete").await;
    terminal.send("/status");
    assert!(terminal.read("版本 3.0.0 已暂存").await.contains("3.0.0"));
    terminal.send("/quit");
    assert_eq!(exit_code(&mut terminal).await, 0);
    server.abort();
}

#[tokio::test]
async fn reconnect_admission_check_does_not_block_quit() {
    let (address, catalog, server) = serve(Offer::Optional, 0, 0).await;
    catalog.close_first_stream.store(true, Ordering::SeqCst);
    let mut terminal = Terminal::start(address, "fixture");
    terminal.read("已订阅").await;
    catalog.hold_access.store(true, Ordering::SeqCst);
    timeout(Duration::from_secs(5), catalog.access_waiting.notified())
        .await
        .unwrap();
    terminal.read("已重新订阅").await;
    terminal.send("/quit");
    assert_eq!(exit_code(&mut terminal).await, 0);
    assert!(catalog.snapshots.load(Ordering::SeqCst) >= 2);
    server.abort();
}

#[tokio::test]
async fn direct_apply_requires_confirmation_when_the_offer_changes() {
    let (address, catalog, server) = serve_with_apply(Offer::Optional, 0, 0, true).await;
    catalog.hold_apply.store(true, Ordering::SeqCst);
    let mut terminal = Terminal::start(address, "fixture");
    terminal.read("已订阅").await;
    terminal.send("/update apply");
    timeout(Duration::from_secs(5), catalog.held_download.notified())
        .await
        .unwrap();
    *catalog.offer_id.lock().unwrap() = "e".repeat(64);
    catalog.hold_apply.store(false, Ordering::SeqCst);
    catalog.release_download.notify_one();

    terminal.read("更新目标已变化").await;
    assert!(terminal.read("请选择").await.contains("取消"));
    assert_eq!(catalog.applications.lock().unwrap().len(), 1);
    terminal.send("1");
    terminal.read("fixture application complete").await;
    assert_eq!(
        catalog.applications.lock().unwrap().as_slice(),
        &[
            json!({"offerId": "f".repeat(64)}),
            json!({"offerId": "e".repeat(64)})
        ]
    );
    terminal.send("/quit");
    assert_eq!(exit_code(&mut terminal).await, 0);
    server.abort();
}

#[tokio::test]
async fn version_denial_exits_before_entering_a_session_or_fetching_the_forced_update() {
    let (address, catalog, server) = serve(Offer::Forced, 0, 0).await;
    *catalog.access.lock().unwrap() = Access::Denied;
    let mut terminal = Terminal::start(address, "fixture");
    terminal.read("当前版本 3.9.0 不在您的灰度授权范围内").await;
    assert!(terminal.read("可回退到版本").await.contains("0.9.0"));
    assert!(terminal.read("下载地址").await.contains(ROLLBACK_URL));
    assert_eq!(exit_code(&mut terminal).await, 0);
    assert_eq!(catalog.snapshots.load(Ordering::SeqCst), 0);
    assert!(catalog.downloads.lock().unwrap().is_empty());
    assert_eq!(catalog.installs.load(Ordering::SeqCst), 0);
    server.abort();
}

#[tokio::test]
async fn access_is_checked_again_before_confirming_an_update() {
    let (address, catalog, server) = serve_with_apply(Offer::Optional, 0, 0, true).await;
    *catalog.access.lock().unwrap() = Access::Unavailable;
    let mut terminal = Terminal::start(address, "fixture");
    terminal.read("已订阅").await;
    terminal.send("/update");
    terminal.read("请选择").await;
    *catalog.access.lock().unwrap() = Access::Denied;
    terminal.send("1");
    assert!(terminal.read("下载地址").await.contains(ROLLBACK_URL));
    assert_eq!(exit_code(&mut terminal).await, 0);
    assert!(catalog.downloads.lock().unwrap().is_empty());
    assert!(catalog.applications.lock().unwrap().is_empty());
    server.abort();
}

async fn serve(
    offer: Offer,
    fail_downloads: usize,
    fail_installs: usize,
) -> (SocketAddr, Arc<Catalog>, JoinHandle<()>) {
    serve_with_apply(offer, fail_downloads, fail_installs, false).await
}

async fn serve_with_apply(
    offer: Offer,
    fail_downloads: usize,
    fail_installs: usize,
    confirmed_apply: bool,
) -> (SocketAddr, Arc<Catalog>, JoinHandle<()>) {
    let catalog = Arc::new(Catalog {
        offer: Mutex::new(offer),
        access: Mutex::new(Access::Allowed),
        confirmed_apply,
        offer_id: Mutex::new("f".repeat(64)),
        version: Mutex::new(TARGET.into()),
        staged_version: Mutex::new(None),
        staged_commit_id: Mutex::new(None),
        staged_sha256: Mutex::new(None),
        snapshots: AtomicUsize::new(0),
        stream_requests: AtomicUsize::new(0),
        close_first_stream: AtomicBool::new(false),
        downloads: Mutex::new(Vec::new()),
        installs: AtomicUsize::new(0),
        applications: Mutex::new(Vec::new()),
        fail_downloads,
        fail_installs,
        restart_after_install: AtomicBool::new(false),
        hold_apply: AtomicBool::new(false),
        prepare_without_receipt: AtomicBool::new(false),
        held_download: Notify::new(),
        release_download: Notify::new(),
        hold_access: AtomicBool::new(false),
        hold_check: AtomicBool::new(false),
        release_check: Notify::new(),
        access_waiting: Notify::new(),
        release_access: Notify::new(),
    });
    let router = Router::new()
        .route(
            "/api/v1/capabilities",
            get(|State(catalog): State<Arc<Catalog>>| async move {
                let mut features = vec!["product_updates"];
                if catalog.confirmed_apply {
                    features.push(updates_and_operations_contracts::wire::APPLY_FEATURE);
                }
                Json(json!({
                    "protocol_version": "codeagent.v1",
                    "transports": ["sse"],
                    "features": features
                }))
            }),
        )
        .route("/api/v1/sessions/fixture/snapshot", get(snapshot))
        .route(
            "/api/v1/status",
            get(|| async {
                Json(json!({
                    "status":"ready", "active_sessions":0,
                    "last_successful_full_backup_unix_seconds":null
                }))
            }),
        )
        .route("/api/v1/sessions/fixture/events/stream", get(events))
        .route("/api/v2/update/check", get(check))
        .route("/api/v2/update/check-version-access", get(version_access))
        .route("/api/v2/update/download", post(download))
        .route("/api/v2/update/install", post(install))
        .route("/api/v2/update/prepare", post(apply))
        .with_state(catalog.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (address, catalog, server)
}

async fn version_access(State(catalog): State<Arc<Catalog>>) -> Response {
    if catalog.hold_access.load(Ordering::SeqCst) {
        catalog.access_waiting.notify_one();
        catalog.release_access.notified().await;
    }
    match *catalog.access.lock().unwrap() {
        Access::Allowed => Json(json!({"code": 200, "data": {"allowed": true}})).into_response(),
        Access::Denied => Json(json!({
            "code": 200,
            "data": {
                "allowed": false,
                "currentVersion": "3.9.0",
                "rollbackPackage": {
                    "packageVersion": "0.9.0",
                    "packageType": "Linux_x64-corefull",
                    "packageName": "authorized.zip",
                    "downloadUrl": ROLLBACK_URL
                }
            }
        }))
        .into_response(),
        Access::Unavailable => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

async fn snapshot(State(catalog): State<Arc<Catalog>>) -> Json<Value> {
    catalog.snapshots.fetch_add(1, Ordering::SeqCst);
    Json(json!({"session_id":"fixture","state":"Active","state_version":0,"last_sequence":0}))
}

async fn events(State(catalog): State<Arc<Catalog>>) -> Response {
    let first = catalog.stream_requests.fetch_add(1, Ordering::SeqCst) == 0;
    Response::builder()
        .header(header::CONTENT_TYPE, "text/event-stream")
        .body(Body::from_stream(
            if first && catalog.close_first_stream.load(Ordering::SeqCst) {
                futures_util::stream::empty::<Result<&'static str, std::io::Error>>().boxed()
            } else {
                futures_util::stream::pending::<Result<&'static str, std::io::Error>>().boxed()
            },
        ))
        .unwrap()
}

async fn check(State(catalog): State<Arc<Catalog>>) -> Json<Value> {
    if catalog.hold_check.load(Ordering::SeqCst) {
        catalog.release_check.notified().await;
    }
    let offer = *catalog.offer.lock().unwrap();
    if matches!(offer, Offer::SilentFailure) {
        return Json(json!({"silentUpdateFailed":true, "currentVersion":"1.0.0"}));
    }
    if matches!(offer, Offer::Withdrawn | Offer::Undetermined) {
        let mut response = json!({"offer":null, "currentVersion":"1.0.0"});
        response["stagedVersion"] = json!(*catalog.staged_version.lock().unwrap());
        response["stagedCommitId"] = json!(*catalog.staged_commit_id.lock().unwrap());
        response["stagedSha256"] = json!(*catalog.staged_sha256.lock().unwrap());
        if matches!(offer, Offer::Withdrawn) {
            response["forceUpdateCleared"] = json!(true);
        }
        return Json(response);
    }
    let version = catalog.version.lock().unwrap().clone();
    let staged_version = catalog.staged_version.lock().unwrap().clone();
    let staged_commit_id = catalog.staged_commit_id.lock().unwrap().clone();
    let staged_sha256 = catalog.staged_sha256.lock().unwrap().clone();
    Json(json!({
        "offer": null,
        "offerId": catalog.confirmed_apply.then(|| catalog.offer_id.lock().unwrap().clone()),
        "disabledAt": null,
        "currentVersion": "1.0.0",
        "stagedVersion": staged_version,
        "stagedCommitId": staged_commit_id,
        "stagedSha256": staged_sha256,
        "version": version,
        "download_url": CANDIDATE_URL,
        "sha256": "a".repeat(64),
        "force": matches!(offer, Offer::Forced | Offer::Background),
        "backgroundPreparation": matches!(offer, Offer::Background),
        "forceUpdateCleared": matches!(offer, Offer::OptionalAfterWithdrawal),
    }))
}

async fn apply(State(catalog): State<Arc<Catalog>>, body: Bytes) -> Response {
    let request = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body).expect("valid update request")
    };
    catalog.applications.lock().unwrap().push(request);
    if catalog.prepare_without_receipt.load(Ordering::SeqCst) {
        *catalog.staged_version.lock().unwrap() = Some("3.0.0".into());
        *catalog.staged_sha256.lock().unwrap() = Some("a".repeat(64));
        return (
            [(header::CONTENT_TYPE, "text/event-stream")],
            "data: {\"type\":\"complete\",\"success\":true,\"message\":\"fixture prepare complete\",\"should_exit\":false}\n\n",
        )
            .into_response();
    }
    if catalog.hold_apply.load(Ordering::SeqCst) {
        catalog.held_download.notify_one();
        catalog.release_download.notified().await;
        return (
            [(header::CONTENT_TYPE, "text/event-stream")],
            "data: {\"type\":\"complete\",\"success\":false,\"error_code\":\"update_offer_changed\",\"message\":\"fixture rejected offer\"}\n\n",
        ).into_response();
    }
    let should_exit = catalog.restart_after_install.load(Ordering::SeqCst);
    let result = json!({
        "type": "complete", "success": true, "message": "fixture application complete",
        "should_exit": should_exit,
        "receipt": {
            "installed_version": catalog.version.lock().unwrap().as_str(),
            "previous_version": "1.0.0", "activated": false, "success": true,
            "staged": true, "should_exit": should_exit, "message": "fixture application complete",
        },
    });
    let body = format!(
        "data: {{\"type\":\"progress\",\"percent\":50,\"downloaded\":50,\"total\":100}}\n\ndata: {result}\n\n",
    );
    ([(header::CONTENT_TYPE, "text/event-stream")], body).into_response()
}

async fn download(State(catalog): State<Arc<Catalog>>, Json(request): Json<Value>) -> Response {
    let fail = {
        let mut downloads = catalog.downloads.lock().unwrap();
        downloads.push(request);
        downloads.len() <= catalog.fail_downloads
    };
    if fail {
        catalog.held_download.notify_one();
        catalog.release_download.notified().await;
        return (
            [(header::CONTENT_TYPE, "text/event-stream")],
            "data: {\"type\":\"complete\",\"success\":false,\"message\":\"fixture download failed\"}\n\n",
        ).into_response();
    }
    (
        [(header::CONTENT_TYPE, "text/event-stream")],
        concat!(
            "data: {\"type\":\"progress\",\"percent\":50,\"downloaded\":50,\"total\":100}\n\n",
            "data: {\"type\":\"complete\",\"success\":true,\"message\":\"download complete\",",
            "\"local_path\":\"fixture-receipt\"}\n\n"
        ),
    )
        .into_response()
}

async fn install(State(catalog): State<Arc<Catalog>>, Json(request): Json<Value>) -> Json<Value> {
    assert_eq!(request["localPath"], "fixture-receipt");
    let install = catalog.installs.fetch_add(1, Ordering::SeqCst);
    let success = install >= catalog.fail_installs;
    let forced = matches!(*catalog.offer.lock().unwrap(), Offer::Forced);
    Json(json!({
        "installed_version": catalog.version.lock().unwrap().as_str(),
        "previous_version": "1.0.0",
        "activated": !forced,
        "success": success,
        "staged": forced,
        "should_exit": !success || catalog.restart_after_install.load(Ordering::SeqCst),
        "message": if success { "fixture installation complete" } else { "fixture installation failed" },
    }))
}

async fn exit_code(terminal: &mut Terminal) -> i32 {
    timeout(Duration::from_secs(8), async {
        while terminal.output.recv().await.is_some() {}
    })
    .await
    .expect("更新对话结束后终端应退出");
    terminal.child.wait().unwrap().code().unwrap()
}
