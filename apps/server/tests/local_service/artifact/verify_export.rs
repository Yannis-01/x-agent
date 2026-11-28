//! 真实审批和副作用落盘后，导出只接受有凭证的内容。

use super::*;

pub(super) async fn assert_approved_artifact(
    db: &Connection,
    path: &Path,
    addr: SocketAddr,
    auth: &str,
) {
    let (version, id): (i64, String) = db
        .query_row(
            "SELECT s.state_version, i.invocation_id FROM sessions s JOIN turns t USING(session_id)
         JOIN invocations i USING(turn_id)
         WHERE s.session_id='artifact' AND i.plugin_id='codeagent.tool.artifact'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    let uri = "/api/v1/sessions/artifact/export";
    let mut command =
        json!({"request_id":"export-r","idempotency_key":"export-k","state_version":version});
    let preview = request(addr, "POST", uri, auth, &command.to_string()).await;
    assert!(preview.starts_with("HTTP/1.1 202"), "{preview}");
    command["confirmation_token"] = response_body(&preview)["confirmation_token"].clone();
    let original = path.join("artifacts").join(format!("{id}.txt"));
    std::fs::write(&original, b"invalid synthetic content").unwrap();
    let rejected = request(addr, "POST", uri, auth, &command.to_string()).await;
    assert!(rejected.starts_with("HTTP/1.1 409"), "{rejected}");
    std::fs::write(&original, CONTENT).unwrap();
    let accepted = request(addr, "POST", uri, auth, &command.to_string()).await;
    assert!(accepted.starts_with("HTTP/1.1 202"), "{accepted}");
    let response = response_body(&accepted);
    let bytes =
        crate::session_export::download(addr, response["download_path"].as_str().unwrap(), auth)
            .await;
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
    let mut content = String::new();
    std::io::Read::read_to_string(
        &mut zip
            .by_name(&format!("attachments/artifacts/{id}.txt"))
            .unwrap(),
        &mut content,
    )
    .unwrap();
    assert_eq!(content, CONTENT);
    let facts: Vec<Value> = serde_json::from_reader(zip.by_name("events.json").unwrap()).unwrap();
    assert!(
        facts
            .iter()
            .any(|fact| fact["event_type"] == "ApprovalResolved"
                && fact["data"]["decision"] == "approved")
    );
    assert!(
        facts
            .iter()
            .any(|fact| fact["event_type"] == "InvocationCompleted"
                && fact["data"]["outcome"] == "completed")
    );
}
