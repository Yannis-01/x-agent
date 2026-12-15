//! 验证关键内建执行组件的离线变更与真实 HTTP 业务恢复。

use super::{
    LocalService, TOKEN,
    builtin_persistence::{
        Running, assert_reply, assert_status, authorization, body, enter_maintenance, post,
        transition,
    },
    get, loopback,
};
use core_bootstrap::{
    BuiltinPersistenceAction as Action, BuiltinPersistencePhase as Phase, BuiltinPluginTarget,
    builtin_plugin_receipt, builtin_plugin_status, confirm_builtin_plugin, preview_builtin_plugin,
};
use serde_json::json;
use std::{io, path::Path};

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn offline_policy_reattaches_before_business_admission() {
    exercise_reattachment(BuiltinPluginTarget::Policy, BuiltinPluginTarget::Kernel).await;
}

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn offline_kernel_reattaches_before_business_admission() {
    exercise_reattachment(BuiltinPluginTarget::Kernel, BuiltinPluginTarget::Policy).await;
}

async fn exercise_reattachment(target: BuiltinPluginTarget, other: BuiltinPluginTarget) {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path();
    let live = enter_maintenance(data).await;
    assert_active_fibers(live.address).await;
    assert_eq!(
        preview_builtin_plugin(data, target, Action::Disable, "while-running", 0)
            .err()
            .expect("在线服务应阻止离线预览")
            .kind(),
        io::ErrorKind::WouldBlock
    );
    live.stop().await;

    assert_phase(data, target, 0, Phase::Enabled);
    let preview = preview_builtin_plugin(data, target, Action::Disable, "disable", 0).unwrap();
    assert!(confirm_builtin_plugin(data, target, Action::Disable, "disable", 0, "wrong").is_err());
    assert_phase(data, target, 0, Phase::Enabled);
    let disabled =
        confirm_builtin_plugin(data, target, Action::Disable, "disable", 0, &preview.token)
            .unwrap();
    assert_eq!(disabled.target, target);
    assert_eq!(disabled.phase, Phase::Disabled);
    assert_eq!(disabled.revision, 1);
    assert_eq!(
        builtin_plugin_receipt(data, target, Action::Disable, "disable").unwrap(),
        Some(disabled)
    );
    // 全局修订推进一次；已有离线变更期间不能再停用另一个关键组件。
    assert_phase(data, other, 1, Phase::Enabled);
    assert!(preview_builtin_plugin(data, other, Action::Disable, "disable-other", 1).is_err());
    let blocked = LocalService::open(data, loopback(), TOKEN)
        .await
        .err()
        .expect("关键组件停用时不得启动业务服务");
    assert_eq!(blocked.kind(), io::ErrorKind::PermissionDenied);

    let preview = preview_builtin_plugin(data, target, Action::Reattach, "reattach", 1).unwrap();
    assert!(
        confirm_builtin_plugin(
            data,
            target,
            Action::Reattach,
            "reattach",
            0,
            &preview.token
        )
        .is_err()
    );
    assert_phase(data, target, 1, Phase::Disabled);
    confirm_builtin_plugin(
        data,
        target,
        Action::Reattach,
        "reattach",
        1,
        &preview.token,
    )
    .unwrap();
    assert_phase(data, target, 2, Phase::ReattachPending);
    assert!(preview_builtin_plugin(data, other, Action::Disable, "disable-other", 2).is_err());

    let stopping = LocalService::open(data, loopback(), TOKEN).await.unwrap();
    stopping.serve_until(std::future::ready(())).await.unwrap();
    assert_phase(data, target, 2, Phase::ReattachPending);

    let live = Running::start(data).await;
    assert_active_fibers(live.address).await;
    assert_reply(
        &get(live.address, "/api/v1/admin/maintenance", &authorization()).await,
        200,
        &json!({"phase":"maintenance","revision":1}),
    );
    assert_status(
        &get(
            live.address,
            "/api/v1/sessions/preserved-before-disable/snapshot",
            &authorization(),
        )
        .await,
        200,
    );
    let create = json!({"session_id":"reopened-after-offline-change"});
    assert_status(&post(live.address, "/api/v1/sessions", &create).await, 503);
    transition(
        live.address,
        "/api/v1/admin/maintenance/exit",
        "exit-after-reattach",
        1,
        "ready",
        2,
    )
    .await;
    assert_status(&post(live.address, "/api/v1/sessions", &create).await, 201);
    live.stop().await;
    assert_phase(data, target, 3, Phase::Enabled);
    assert_phase(data, other, 3, Phase::Enabled);
}

fn assert_phase(data: &Path, target: BuiltinPluginTarget, revision: u64, phase: Phase) {
    let state = builtin_plugin_status(data, target).unwrap();
    assert_eq!(state.target, target);
    assert_eq!(state.revision, revision);
    assert_eq!(state.phase, phase);
}

async fn assert_active_fibers(address: std::net::SocketAddr) {
    let response = get(address, "/api/v1/status", &authorization()).await;
    assert_status(&response, 200);
    assert_eq!(
        body(&response)["observations"]["cordis"],
        json!({
            "active_fibers": 48,
            "pending_fibers": 0,
            "transitioning_fibers": 0,
            "unavailable_fibers": 0
        })
    );
}
