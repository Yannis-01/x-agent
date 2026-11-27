//! WASI 在线测试共用的 HTTP 查询和确认协议。

use super::{SocketAddr, TOKEN, Value, get, json, request};

pub(super) fn headers() -> String {
    format!("Authorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\n")
}

pub(super) async fn view(address: SocketAddr, plugin: &str) -> Value {
    let response = get(
        address,
        &format!("/api/v1/plugins/{plugin}/runtime"),
        &headers(),
    )
    .await;
    let (status, body) = json_response(&response);
    assert_eq!(status, 200, "{response}");
    assert_eq!(body["plugin_id"], plugin);
    body
}

pub(super) fn command(id: &str, revision: u64, version: &str, digest: &str) -> Value {
    json!({"request_id":id,"idempotency_key":id,"expected_revision":revision,
        "target_version":version,"package_sha256":digest})
}

pub(super) async fn manage(
    address: SocketAddr,
    plugin: &str,
    action: &str,
    body: &Value,
) -> (u16, Value) {
    let response = request(
        address,
        "POST",
        &format!("/api/v1/plugins/{plugin}/{action}"),
        &headers(),
        &body.to_string(),
    )
    .await;
    json_response(&response)
}

pub(super) async fn confirm(
    address: SocketAddr,
    plugin: &str,
    action: &str,
    id: &str,
    revision: u64,
    version: &str,
    digest: &str,
) {
    let mut command = command(id, revision, version, digest);
    let (status, preview) = manage(address, plugin, action, &command).await;
    assert_eq!(status, 202, "{preview}");
    assert_eq!(preview["state"], "confirmation_required");
    command["confirmation_token"] = preview["confirmation_token"].clone();
    let (status, result) = manage(address, plugin, action, &command).await;
    assert_eq!(status, 202, "{result}");
    assert_eq!(result["state"], "applied");
    assert_eq!(result["revision"], revision + 1);
}

fn json_response(response: &str) -> (u16, Value) {
    let (header, body) = response.split_once("\r\n\r\n").unwrap();
    let status = header.split_whitespace().nth(1).unwrap().parse().unwrap();
    let value = serde_json::from_str(body).unwrap_or_else(|_| panic!("{response}"));
    (status, value)
}
