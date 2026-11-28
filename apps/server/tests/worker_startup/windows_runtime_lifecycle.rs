//! 用真实签名包和隔离进程验证 HTTP 插件切流与回滚。

use super::{
    http::{http_with_bearer, http_with_headers},
    *,
};
use core_bootstrap::device_credentials::{IssuedToken, TokenScope};
use serde_json::{Value, json};
use std::net::SocketAddr;
use tokio::{sync::oneshot, time::timeout};

const RUNTIME: &str = "/api/v1/plugins/fixture.worker/runtime";
pub(super) const LAUNCHER: &str = "fixture-token";

#[tokio::test]
async fn signed_worker_upgrade_rollback_and_disable_are_confirmed_and_versioned() {
    let data = tempfile::tempdir().unwrap();
    let (trust, stable) = install(data.path(), "1.0.0", false);
    let (_, unhealthy) = install(data.path(), "1.1.0", true);
    let (_, replacement) = install(data.path(), "1.2.0", false);
    let service = open_control_worker(data.path(), trust.clone(), &stable).await;
    let ordinary_scope = [TokenScope::Read, TokenScope::Write];
    let first = issue_device(&service, "desktop-a", &ordinary_scope);
    let second = issue_device(&service, "desktop-b", &ordinary_scope);
    let (operator, other_operator) = (first.expose_secret(), second.expose_secret());
    let csrf = service
        .device_credentials()
        .unwrap()
        .browser_csrf_proof(operator);
    let address = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let runner = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));

    let initial = snapshot(address).await;
    let revision = initial["revision"].as_u64().unwrap();
    assert_active(&initial, "1.0.0", &stable);
    assert_eq!(initial["worker_health"]["managed"], true);
    assert_eq!(initial["worker_health"]["connection"], "ready");
    assert!(initial["worker_health"].get("window").is_none());
    assert_eq!(initial["worker_health"]["resources"]["active_calls"], 0);
    assert_eq!(
        initial["worker_health"]["dependencies"],
        serde_json::json!({"state":"satisfied", "bound_services":0, "missing_optional_services":0})
    );
    let staged = data.path().join("worker-runtime");
    let original_process = staged_workers(&staged);
    assert_eq!(original_process.len(), 1);

    // 没完成健康握手的已签名候选不能切换路由，也不能推进管理版本。
    let failed = confirmed_body(
        address, LAUNCHER, "upgrade", "bad", revision, "1.1.0", &unhealthy,
    )
    .await;
    let (code, body) = manage(address, LAUNCHER, "upgrade", &failed).await;
    assert_eq!(code, 503, "{body}");
    assert_eq!(body["retryable"], false);
    let (code, replay) = manage(address, LAUNCHER, "upgrade", &failed).await;
    assert_eq!(code, 503, "{replay}");
    assert_eq!(replay["retryable"], false);
    let after_failure = snapshot(address).await;
    assert_eq!(after_failure["revision"], revision);
    assert_active(&after_failure, "1.0.0", &stable);
    timeout(Duration::from_secs(5), async {
        while staged_workers(&staged) != original_process {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("健康探测失败只清理候选进程的暂存目录");

    let promote = confirmed_body(
        address,
        operator,
        "upgrade",
        "good",
        revision,
        "1.2.0",
        &replacement,
    )
    .await;
    // 同一用户的另一台已授权设备也不能消费这次确认。
    assert_eq!(
        manage(address, other_operator, "upgrade", &promote).await.0,
        409
    );
    let bad_csrf = format!(
        "Origin: http://{address}\r\nx-codeagent-csrf: {}\r\n",
        "0".repeat(64)
    );
    let denied = http_with_headers(
        address,
        "POST",
        "/api/v1/plugins/fixture.worker/upgrade",
        &promote.to_string(),
        operator,
        &bad_csrf,
    )
    .await;
    assert!(denied.starts_with("HTTP/1.1 403"), "{denied}");
    let mut wrong_digest = promote.clone();
    wrong_digest["package_sha256"] = json!(unhealthy);
    assert_eq!(
        manage(address, operator, "upgrade", &wrong_digest).await.0,
        409
    );
    assert_active(&snapshot(address).await, "1.0.0", &stable);

    let browser_headers = format!("Origin: http://{address}\r\nx-codeagent-csrf: {csrf}\r\n");
    let accepted = http_with_headers(
        address,
        "POST",
        "/api/v1/plugins/fixture.worker/upgrade",
        &promote.to_string(),
        operator,
        &browser_headers,
    )
    .await;
    assert!(accepted.starts_with("HTTP/1.1 202"), "{accepted}");
    // 原确认请求重放只读取回执，同一命令不能再次切流。
    assert_applied(
        manage(address, operator, "upgrade", &promote).await,
        revision + 1,
    );
    assert_eq!(
        manage(address, other_operator, "upgrade", &promote).await.0,
        409
    );
    let promoted = snapshot(address).await;
    assert_active(&promoted, "1.2.0", &replacement);
    assert_eq!(promoted["previous_version"], "1.0.0");
    assert_eq!(promoted["previous_package_sha256"], stable);
    let stale = json!({
        "request_id": "stale",
        "idempotency_key": "stale",
        "expected_revision": revision,
        "target_version": "1.0.0",
        "package_sha256": stable,
    });
    assert_eq!(manage(address, LAUNCHER, "rollback", &stale).await.0, 409);
    assert_active(&snapshot(address).await, "1.2.0", &replacement);

    stop.send(()).unwrap();
    timeout(Duration::from_secs(8), runner)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(staged_workers(&staged).is_empty());

    // 上一包的身份跨重启保留，回滚时必须重新启动并校验这一份签名包。
    let service = open_control_worker(data.path(), trust.clone(), &stable).await;
    let managed_scope = [TokenScope::PluginManage];
    let first_managed = issue_device(&service, "operator-a", &managed_scope);
    let second_managed = issue_device(&service, "operator-b", &managed_scope);
    let address = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let runner = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));
    let recovered = snapshot(address).await;
    assert_active(&recovered, "1.2.0", &replacement);
    assert_eq!(recovered["revision"], revision + 1);
    assert_eq!(recovered["previous_version"], "1.0.0");
    assert_eq!(recovered["previous_package_sha256"], stable);

    let rollback = confirmed_body(
        address,
        first_managed.expose_secret(),
        "rollback",
        "rollback",
        revision + 1,
        "1.0.0",
        &stable,
    )
    .await;
    assert_eq!(
        manage(
            address,
            second_managed.expose_secret(),
            "rollback",
            &rollback
        )
        .await
        .0,
        409
    );
    assert_applied(
        manage(
            address,
            first_managed.expose_secret(),
            "rollback",
            &rollback,
        )
        .await,
        revision + 2,
    );
    assert_active(&snapshot(address).await, "1.0.0", &stable);

    let disable = confirmed_body(
        address,
        LAUNCHER,
        "disable",
        "disable",
        revision + 2,
        "1.0.0",
        &stable,
    )
    .await;
    assert_applied(
        manage(address, LAUNCHER, "disable", &disable).await,
        revision + 3,
    );
    let disabled = snapshot(address).await;
    assert_eq!(disabled["revision"], revision + 3);
    assert_eq!(disabled["active_version"], Value::Null);
    assert_eq!(disabled["active_package_sha256"], Value::Null);
    assert_eq!(disabled["worker_health"]["connection"], "not_selected");
    assert!(disabled["worker_health"].get("window").is_none());
    assert!(disabled["worker_health"].get("resources").is_none());
    assert!(disabled["worker_health"].get("dependencies").is_none());

    stop.send(()).unwrap();
    timeout(Duration::from_secs(8), runner)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(staged_workers(&staged).is_empty());

    // 相同启动参数不能覆盖持久停用状态，重启后也不应派生子进程。
    let service = open_control_worker(data.path(), trust, &stable).await;
    let address = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let runner = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));
    let restarted = snapshot(address).await;
    assert_eq!(restarted["revision"], revision + 3);
    assert_eq!(restarted["active_version"], Value::Null);
    assert!(staged_workers(&staged).is_empty());
    stop.send(()).unwrap();
    timeout(Duration::from_secs(8), runner)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

fn issue_device(service: &LocalService, device: &str, scopes: &[TokenScope]) -> IssuedToken {
    let credentials = service.device_credentials().unwrap();
    credentials
        .register_device(device, "local-user", "fixture-registration")
        .unwrap();
    credentials
        .issue_token(device, scopes, Duration::from_secs(120))
        .unwrap()
}

async fn open_control_worker(
    data: &Path,
    trust: TrustedKeyRing,
    initial_digest: &str,
) -> LocalService {
    let binding = WorkerBinding::parse(&format!("fixture.worker@1.0.0#{initial_digest}")).unwrap();
    let profile = Profile::default();
    LocalService::open_with_runtime(
        data,
        "127.0.0.1:0".parse().unwrap(),
        LAUNCHER,
        &profile,
        trust,
        async |service| service.attach_installed_worker(binding, &profile).await,
        |_| Ok(()),
    )
    .await
    .unwrap()
}

fn install(data: &Path, version: &str, omit_health: bool) -> (TrustedKeyRing, String) {
    let (zip, trust) =
        signed_fixture_version(data, version, false, "fixture_reader", false, omit_health);
    let package = data.join(format!("worker-{version}.zip"));
    std::fs::write(&package, &zip).unwrap();
    install_local_plugin(data, &package, &trust).unwrap();
    (trust, hex::encode(Sha256::digest(&zip)))
}

pub(super) async fn snapshot(address: SocketAddr) -> Value {
    let (code, snapshot) = request(address, "GET", RUNTIME, "", LAUNCHER).await;
    assert_eq!(code, 200, "{snapshot}");
    assert_eq!(snapshot["plugin_id"], "fixture.worker");
    snapshot
}

pub(super) async fn manage(
    address: SocketAddr,
    token: &str,
    action: &str,
    body: &Value,
) -> (u16, Value) {
    request(
        address,
        "POST",
        &format!("/api/v1/plugins/fixture.worker/{action}"),
        &body.to_string(),
        token,
    )
    .await
}

pub(super) async fn confirmed_body(
    address: SocketAddr,
    token: &str,
    action: &str,
    id: &str,
    revision: u64,
    version: &str,
    digest: &str,
) -> Value {
    let mut command = json!({
        "request_id": id,
        "idempotency_key": id,
        "expected_revision": revision,
        "target_version": version,
        "package_sha256": digest,
    });
    let (code, preview) = manage(address, token, action, &command).await;
    assert_eq!(code, 202, "{preview}");
    assert_eq!(preview["state"], "confirmation_required");
    assert_eq!(preview["revision"], revision);
    assert_eq!(preview["target_version"], version);
    assert_eq!(preview["package_sha256"], digest);
    command["confirmation_token"] = json!(preview["confirmation_token"].as_str().unwrap());
    command
}

async fn request(
    address: SocketAddr,
    method: &str,
    path: &str,
    body: &str,
    token: &str,
) -> (u16, Value) {
    let response = timeout(
        Duration::from_secs(15),
        http_with_bearer(address, method, path, body, token),
    )
    .await
    .expect("本机 Worker 管理 API 未及时完成");
    let (headers, body) = response.split_once("\r\n\r\n").unwrap();
    let status = headers.split_whitespace().nth(1).unwrap().parse().unwrap();
    let body = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_str(body).unwrap_or_else(|_| panic!("{response}"))
    };
    (status, body)
}

fn staged_workers(directory: &Path) -> Vec<std::ffi::OsString> {
    let mut entries: Vec<_> = std::fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    entries.sort_unstable();
    entries
}

fn assert_active(snapshot: &Value, version: &str, digest: &str) {
    assert_eq!(snapshot["active_version"], version);
    assert_eq!(snapshot["active_package_sha256"], digest);
}

pub(super) fn assert_applied((code, body): (u16, Value), revision: u64) {
    assert_eq!(code, 202, "{body}");
    assert_eq!(body["state"], "applied");
    assert_eq!(body["revision"], revision);
}
