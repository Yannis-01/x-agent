//! 单产物读取沿用真实审批和文件发布，验证正常下载、作用域和篡改拒绝。

use super::*;
use sha2::{Digest, Sha256};

pub(super) async fn assert_feature_and_empty_catalog(addr: SocketAddr, auth: &str) {
    let response = request(addr, "GET", "/api/v1/capabilities", auth, "").await;
    assert!(
        response_body(&response)["features"]
            .as_array()
            .unwrap()
            .contains(&json!("session_artifacts"))
    );
    let list = "/api/v1/sessions/artifact/artifacts";
    let response = request(addr, "GET", list, auth, "").await;
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert_eq!(
        response_body(&response),
        json!({"artifacts": [], "next_after": null})
    );
}

pub(super) async fn assert_read_boundaries(
    db: &Connection,
    root: &Path,
    addr: SocketAddr,
    auth: &str,
    foreign_auth: &str,
) {
    let id: String = db
        .query_row(
            "SELECT invocation_id FROM managed_artifact_invocations WHERE phase='Completed'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let list = "/api/v1/sessions/artifact/artifacts";
    let uri = format!("{list}/{id}");
    let anonymous = request(addr, "GET", &uri, "", "").await;
    assert!(anonymous.starts_with("HTTP/1.1 401"), "{anonymous}");
    for path in [list, uri.as_str()] {
        let foreign = request(addr, "GET", path, foreign_auth, "").await;
        assert!(foreign.starts_with("HTTP/1.1 401"), "{foreign}");
    }
    for path in [format!("{list}/bad"), format!("{list}?after=bad")] {
        let invalid = request(addr, "GET", &path, auth, "").await;
        assert!(invalid.starts_with("HTTP/1.1 400"), "{invalid}");
    }
    let response = request(addr, "GET", list, auth, "").await;
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert_eq!(
        response_body(&response),
        json!({
            "artifacts": [{"artifact_id": id, "content_digest": format!("{:x}", Sha256::digest(CONTENT))}],
            "next_after": null
        })
    );
    let response = request(addr, "GET", &format!("{list}?after={id}"), auth, "").await;
    assert_eq!(
        response_body(&response),
        json!({"artifacts": [], "next_after": null})
    );
    let response = request(addr, "GET", &uri, auth, "").await;
    let (headers, body) = response.split_once("\r\n\r\n").unwrap();
    assert!(headers.starts_with("HTTP/1.1 200"), "{headers}");
    assert!(headers.contains("content-type: text/plain; charset=utf-8"));
    assert!(headers.contains(&format!(
        "content-disposition: attachment; filename=\"{id}.txt\""
    )));
    assert!(headers.contains("x-content-type-options: nosniff"));
    assert!(headers.contains("cache-control: no-store"));
    assert_eq!(body, CONTENT);
    // 一个没有产物的有效 Session 也不能读取其他 Session 的产物。
    let created = request(
        addr,
        "POST",
        "/api/v1/sessions",
        auth,
        r#"{"session_id":"another"}"#,
    )
    .await;
    assert!(created.starts_with("HTTP/1.1 201"), "{created}");
    let unrelated = format!("/api/v1/sessions/another/artifacts/{id}");
    let response = request(addr, "GET", &unrelated, auth, "").await;
    assert!(response.starts_with("HTTP/1.1 404"), "{response}");
    let path = root.join("artifacts").join(format!("{id}.txt"));
    std::fs::write(&path, b"tampered").unwrap();
    let response = request(addr, "GET", &uri, auth, "").await;
    assert!(response.starts_with("HTTP/1.1 409"), "{response}");
    assert!(!response.contains("tampered"));
    std::fs::write(path, CONTENT).unwrap();
}
