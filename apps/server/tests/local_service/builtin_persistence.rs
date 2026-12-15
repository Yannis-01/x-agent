//! 从真实 HTTP 维护阶段进入离线装配变更，验证原 SQLite 数据和服务接纳的边界。

use super::*;
use core_bootstrap::{
    BuiltinPersistenceAction as Action, BuiltinPersistencePhase as Phase,
    builtin_persistence_status, confirm_builtin_persistence, preview_builtin_persistence,
};
use serde_json::{Value, json};
use std::{fs, io, path::Path};
use tokio::task::JoinHandle;

const ENTER: &str = "/api/v1/admin/maintenance/enter";
const EXIT: &str = "/api/v1/admin/maintenance/exit";
const STATE: &str = "/api/v1/admin/maintenance";
const SESSIONS: &str = "/api/v1/sessions";

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn offline_persistence_disable_preserves_primary_and_reattaches_in_maintenance() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path();
    let live = enter_maintenance(data).await;
    // 正在运行的服务持有实例锁。即使已经进入维护，也不能在线改装配。
    assert!(
        preview_builtin_persistence(data, Action::Disable, "disable-while-running", 0).is_err()
    );
    live.stop().await;
    assert_phase(data, 0, Phase::Enabled);

    apply(
        data,
        Action::Disable,
        "disable-persistence",
        0,
        Phase::Disabled,
    );
    let database = data.join("db/codeagent.sqlite");
    let before = database_files(&database);
    assert!(before[0].as_ref().is_some_and(|bytes| !bytes.is_empty()));
    assert_eq!(
        startup_error(data).await.kind(),
        io::ErrorKind::PermissionDenied
    );
    assert_eq!(database_files(&database), before);
    assert_phase(data, 1, Phase::Disabled);
    let occupied = std::net::TcpListener::bind(loopback()).unwrap();
    let blocked = LocalService::open(data, occupied.local_addr().unwrap(), TOKEN)
        .await
        .err()
        .expect("停用状态不应启动");
    assert_eq!(blocked.kind(), io::ErrorKind::PermissionDenied);
    assert_eq!(database_files(&database), before);

    // 主库不可见时仍由外部装配状态先阻止启动，禁止误建空库。
    let parked = data.join("db/fixture-original.sqlite");
    fs::rename(&database, &parked).unwrap();
    assert_eq!(
        startup_error(data).await.kind(),
        io::ErrorKind::PermissionDenied
    );
    assert!(!database.exists());
    fs::rename(&parked, &database).unwrap();
    assert_eq!(database_files(&database), before);

    apply(
        data,
        Action::Reattach,
        "reattach-persistence",
        1,
        Phase::ReattachPending,
    );
    let reopened = Running::start(data).await;
    assert_reply(
        &get(reopened.address, STATE, &authorization()).await,
        200,
        &json!({"phase":"maintenance","revision":1}),
    );
    assert_status(
        &get(
            reopened.address,
            "/api/v1/sessions/preserved-before-disable/snapshot",
            &authorization(),
        )
        .await,
        200,
    );
    let create = json!({"session_id":"created-after-reattach"});
    assert_status(&post(reopened.address, SESSIONS, &create).await, 503);
    transition(reopened.address, EXIT, "exit-after-reattach", 1, "ready", 2).await;
    assert_status(&post(reopened.address, SESSIONS, &create).await, 201);
    reopened.stop().await;
    assert_phase(data, 3, Phase::Enabled);
}

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn pending_reattach_rejects_missing_primary_and_another_database() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path();
    prepare_pending_reattachment(data).await;

    let database = data.join("db/codeagent.sqlite");
    let before = database_files(&database);
    let parked = data.join("db/fixture-original.sqlite");
    fs::rename(&database, &parked).unwrap();
    assert_pending_startup_denied(data).await;
    assert!(!database.exists(), "缺失主库时不得创建新的 SQLite 文件");

    fs::write(&database, []).unwrap();
    assert_pending_startup_denied(data).await;
    assert_eq!(fs::read(&database).unwrap(), b"");

    // 另一份库也有同一修订的稳定维护记录，仍不能代替原库。
    let foreign = tempfile::tempdir().unwrap();
    enter_maintenance(foreign.path()).await.stop().await;
    fs::copy(foreign.path().join("db/codeagent.sqlite"), &database).unwrap();
    let foreign_files = database_files(&database);
    assert_pending_startup_denied(data).await;
    assert_eq!(database_files(&database), foreign_files);

    fs::remove_file(&database).unwrap();
    fs::rename(&parked, &database).unwrap();
    assert_eq!(database_files(&database), before);

    // 原库已归还，但监听装配仍可能失败，此时不能提交启用。
    let occupied = std::net::TcpListener::bind(loopback()).unwrap();
    let blocked = LocalService::open(data, occupied.local_addr().unwrap(), TOKEN)
        .await
        .err()
        .expect("占用地址不应监听成功");
    assert!(matches!(
        blocked.kind(),
        io::ErrorKind::AddrInUse | io::ErrorKind::PermissionDenied
    ));
    drop(occupied);
    assert_phase(data, 2, Phase::ReattachPending);

    // 在核对原库后人为中断启动装配，确认待重新装配仍可由下一次启动完成。
    let failure = "injected reattachment runtime preparation failure";
    let broken = LocalService::open_with_runtime(
        data,
        loopback(),
        TOKEN,
        &codeagent_plugin_configuration_and_feature_flags::Profile::default(),
        codeagent_plugin_extension_management::TrustedKeyRing::default(),
        async |_: &mut LocalService| Err(io::Error::other(failure)),
        |_| panic!("运行时装配失败后不应准备凭据"),
    )
    .await
    .err()
    .expect("注入运行时装配失败后不应启动");
    assert_eq!(broken.to_string(), failure);
    assert_phase(data, 2, Phase::ReattachPending);

    assert_reattaches_in_maintenance(data).await;
}

pub(super) async fn prepare_pending_reattachment(data: &Path) {
    enter_maintenance(data).await.stop().await;
    apply(
        data,
        Action::Disable,
        "disable-for-reattachment",
        0,
        Phase::Disabled,
    );
    apply(
        data,
        Action::Reattach,
        "confirm-reattachment",
        1,
        Phase::ReattachPending,
    );
}

pub(super) async fn assert_reattaches_in_maintenance(data: &Path) {
    let reopened = Running::start(data).await;
    assert_reply(
        &get(reopened.address, STATE, &authorization()).await,
        200,
        &json!({"phase":"maintenance","revision":1}),
    );
    assert_eq!(
        core_bootstrap::StatusFile::new(data)
            .read()
            .unwrap()
            .unwrap()
            .reason_code,
        core_bootstrap::ReasonCode::OperatorMaintenance
    );
    reopened.stop().await;
    assert_phase(data, 3, Phase::Enabled);
}

fn apply(data: &Path, action: Action, request: &str, revision: u64, phase: Phase) {
    let before = builtin_persistence_status(data).unwrap();
    let token = preview_builtin_persistence(data, action, request, revision)
        .unwrap()
        .token;
    let mut invalid = token.clone();
    let wrong = if invalid.starts_with('0') { "1" } else { "0" };
    invalid.replace_range(..1, wrong);
    assert!(confirm_builtin_persistence(data, action, request, revision, &invalid).is_err());
    assert_eq!(builtin_persistence_status(data).unwrap(), before);
    let saved = confirm_builtin_persistence(data, action, request, revision, &token).unwrap();
    assert_eq!(saved.revision, revision + 1);
    assert_eq!(saved.phase, phase);
    assert_eq!(
        confirm_builtin_persistence(data, action, request, revision, &token).unwrap(),
        saved
    );
}

pub(super) fn assert_phase(data: &Path, revision: u64, phase: Phase) {
    let state = builtin_persistence_status(data).unwrap();
    assert_eq!(state.revision, revision);
    assert_eq!(state.phase, phase);
}

fn database_files(database: &Path) -> [Option<Vec<u8>>; 3] {
    [
        "codeagent.sqlite",
        "codeagent.sqlite-wal",
        "codeagent.sqlite-shm",
    ]
    .map(|name| match fs::read(database.with_file_name(name)) {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => panic!("不能读取测试数据库文件 {name}: {error}"),
    })
}

async fn startup_error(data: &Path) -> io::Error {
    match LocalService::open(data, loopback(), TOKEN).await {
        Ok(_) => panic!("停用或缺少同源维护证据时不应启动服务"),
        Err(error) => error,
    }
}

async fn assert_pending_startup_denied(data: &Path) {
    let error = startup_error(data).await;
    assert!(
        matches!(
            error.kind(),
            io::ErrorKind::InvalidData | io::ErrorKind::InvalidInput
        ),
        "{error}"
    );
    assert_phase(data, 2, Phase::ReattachPending);
}

pub(super) struct Running {
    pub(super) address: SocketAddr,
    task: JoinHandle<io::Result<()>>,
}

impl Running {
    pub(super) async fn start(data: &Path) -> Self {
        let service = LocalService::open(data, loopback(), TOKEN).await.unwrap();
        let address = service.local_addr().unwrap();
        let task = tokio::spawn(service.serve_until(std::future::pending()));
        Self { address, task }
    }

    pub(super) async fn stop(self) {
        assert_status(
            &post(
                self.address,
                "/api/v1/status/stop",
                &json!({"confirm":true}),
            )
            .await,
            202,
        );
        timeout(Duration::from_secs(10), self.task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }
}

pub(super) async fn enter_maintenance(data: &Path) -> Running {
    let service = Running::start(data).await;
    let create = json!({"session_id":"preserved-before-disable"});
    assert_status(&post(service.address, SESSIONS, &create).await, 201);
    transition(
        service.address,
        ENTER,
        "enter-for-offline-persistence",
        0,
        "maintenance",
        1,
    )
    .await;
    service
}

pub(super) async fn transition(
    address: SocketAddr,
    route: &str,
    request: &str,
    previous: u64,
    phase: &str,
    revision: u64,
) {
    let mut command =
        json!({"request_id":request,"idempotency_key":request,"expected_revision":previous});
    let preview = post(address, route, &command).await;
    assert_status(&preview, 202);
    let token = body(&preview)["confirmation_token"].clone();
    assert!(token.is_string());
    command["confirmation_token"] = token;
    let confirmed = post(address, route, &command).await;
    assert_reply(&confirmed, 200, &json!({"phase":phase,"revision":revision}));
}

pub(super) fn authorization() -> String {
    format!("Authorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\n")
}

pub(super) async fn post(address: SocketAddr, route: &str, body: &Value) -> String {
    request(address, "POST", route, &authorization(), &body.to_string()).await
}

pub(super) fn assert_status(response: &str, code: u16) {
    let line = response.lines().next().unwrap_or_default();
    assert_eq!(
        line.split_whitespace().nth(1).and_then(|s| s.parse().ok()),
        Some(code),
        "{line}"
    );
}

pub(super) fn assert_reply(response: &str, code: u16, expected: &Value) {
    assert_status(response, code);
    assert_eq!(&body(response), expected);
}

pub(super) fn body(response: &str) -> Value {
    serde_json::from_str(response.split_once("\r\n\r\n").unwrap().1).unwrap()
}
