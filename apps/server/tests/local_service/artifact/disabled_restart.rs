//! 关闭新产物派发后，启动仍可只读核验此前已发布的受控文件。

use super::*;
use codeagent_plugin_agent_runtime_v2::v1::agent_loop::{
    Budget, KernelTextGateway, TextOperation, TextToolCall, TextToolOutcome,
};
use core_contracts::CallContext;
use std::{fs, time::SystemTime};

pub(super) async fn assert_reconciliation_while_disabled(
    db: &Connection,
    path: &Path,
    turn: &str,
    approval: &str,
) {
    let id: String = db
        .query_row(
            "SELECT invocation_id FROM invocations WHERE turn_id=?1 AND kind='Tool'",
            [turn],
            |row| row.get(0),
        )
        .unwrap();
    let file = path.join("artifacts").join(format!("{id}.txt"));
    fs::write(&file, "不同摘要").unwrap();
    let service = LocalService::open(path, loopback(), TOKEN).await.unwrap();
    assert_eq!(invocation_state(db, &id), "OutcomeUnknown");
    assert_eq!(turn_state(db, turn), "Reconcile");
    assert_eq!(fs::read_to_string(&file).unwrap(), "不同摘要");
    service.serve_until(async {}).await.unwrap();

    fs::write(&file, CONTENT).unwrap();
    // 用固定 mtime 确认对账没有重写同一份正文。
    fs::OpenOptions::new()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000))
        .unwrap();
    let modified = file.metadata().unwrap().modified().unwrap();
    let service = LocalService::open(path, loopback(), TOKEN).await.unwrap();
    assert_eq!(invocation_state(db, &id), "Completed");
    assert_eq!(turn_state(db, turn), "Failed");
    let count: i64 = db
        .query_row(
            "SELECT count(*) FROM events WHERE turn_id=?1 AND event_type='InvocationReconciled'",
            [turn],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(count, 1);
    assert_eq!(file.metadata().unwrap().modified().unwrap(), modified);
    assert_file(path);

    let mut request = CallContext::new(
        "new-request".into(),
        "new-trace".into(),
        std::time::Instant::now() + Duration::from_secs(5),
        "local-user".into(),
    );
    request.session_id = Some("artifact".into());
    request.workspace_id = Some("workspace".into());
    request.turn_id = Some(turn.into());
    let call = TextToolCall {
        call_id: "new-effect".into(),
        operation: TextOperation::SaveArtifact,
        text: "不能发布的新产物".into(),
    };
    let gateway = service.artifact_gateway();
    assert!(gateway.approval_capability(&call, &request).is_none());
    assert!(matches!(
        gateway
            .invoke_for_turn(&call, Some(&approval.into()), request, 1, Budget::new(4, 4))
            .await,
        Ok(TextToolOutcome::Denied)
    ));
    assert_file(path);
    drop(gateway);
    service.serve_until(async {}).await.unwrap();
}

fn invocation_state(db: &Connection, id: &str) -> String {
    db.query_row(
        "SELECT side_effect_state FROM invocations WHERE invocation_id=?1",
        [id],
        |row| row.get(0),
    )
    .unwrap()
}

fn turn_state(db: &Connection, turn: &str) -> String {
    db.query_row("SELECT state FROM turns WHERE turn_id=?1", [turn], |row| {
        row.get(0)
    })
    .unwrap()
}
