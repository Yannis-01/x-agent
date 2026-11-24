//! 诊断导出确认和下载维持原命令绑定，长度、地址与摘要逐项校验。

use super::*;
use agent_client_sdk::DiagnosticsExportCommand;
use axum::{
    extract::Path,
    http::{StatusCode, header},
};
use sha2::{Digest, Sha256};
use std::time::{SystemTime, UNIX_EPOCH};

const ARCHIVE: &[u8] = b"PK\x03\x04isolated-diagnostics-fixture";
const EXPORT: &str = "/api/v1/diagnostics/export";
const TOKEN: &str = "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";

#[tokio::test]
async fn diagnostics_validate_the_command_and_archive_without_trusting_the_download_url() {
    let (address, task) = listen(routes()).await;
    let (other, other_task) = listen(routes()).await;
    let client = Client::connect(address, Some("same-device-bearer"))
        .await
        .unwrap();
    let other = Client::connect(other, None).await.unwrap();
    for input in [
        "valid",
        "cross-origin",
        "misbound-path",
        "bad-sha",
        "wrong-length",
        "oversized",
        "invalid-digest",
    ] {
        let command = DiagnosticsExportCommand {
            request_id: input.into(),
            idempotency_key: "persistent-key".into(),
        };
        let challenge = client.prepare_diagnostics_export(&command).await.unwrap();
        assert!(!format!("{challenge:?}").contains(TOKEN));
        assert!(matches!(
            other.confirm_diagnostics_export(&challenge).await,
            Err(ClientError::Protocol(_))
        ));
        let value = client.confirm_diagnostics_export(&challenge).await;
        if matches!(
            input,
            "cross-origin" | "misbound-path" | "oversized" | "invalid-digest"
        ) {
            assert!(matches!(value, Err(ClientError::Protocol(_))), "{input}");
            continue;
        }
        let receipt = value.unwrap();
        assert_eq!(
            client.confirm_diagnostics_export(&challenge).await.unwrap(),
            receipt
        );
        assert!(matches!(
            other.download_diagnostics_export(&receipt).await,
            Err(ClientError::Protocol(_))
        ));
        let result = client.download_diagnostics_export(&receipt).await;
        if input == "valid" {
            assert_eq!(result.unwrap().as_ref(), ARCHIVE);
        } else {
            assert!(matches!(result, Err(ClientError::Protocol(_))));
        }
    }
    task.abort();
    other_task.abort();
}

fn routes() -> Router {
    let expiry = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 60;
    Router::new().route(EXPORT, post(move |headers: http::HeaderMap, Json(command): Json<serde_json::Value>| async move {
        assert_eq!(headers[header::AUTHORIZATION], "Bearer same-device-bearer");
        assert_eq!(command["idempotency_key"], "persistent-key");
        let input = command["request_id"].as_str().unwrap();
        let data = if command.get("confirmation_token").is_none() {
            assert_eq!(command.as_object().unwrap().len(), 2);
            json!({"state":"confirmation_required","confirmation_token":TOKEN,"expires_at_unix_seconds":expiry})
        } else {
            assert_eq!(command["confirmation_token"], TOKEN);
            let handle = "e1".repeat(32);
            let path = match input {
                "cross-origin" => format!("https://foreign.invalid/exports/{handle}"),
                "misbound-path" => format!("/api/v1/diagnostics/exports/{}", "a1".repeat(32)),
                _ => format!("/api/v1/diagnostics/exports/{handle}"),
            };
            let size_bytes = match input {
                "oversized" => 128 * 1024 + 1,
                "wrong-length" => ARCHIVE.len() + 1,
                _ => ARCHIVE.len(),
            };
            let sha256 = match input {
                "bad-sha" => "43".repeat(32),
                "invalid-digest" => "ORIGIN".into(),
                _ => format!("{:x}", Sha256::digest(ARCHIVE)),
            };
            json!({"state":"ready","export_id":handle,"download_path":path,"sha256":sha256,"size_bytes":size_bytes,
                "expires_at_unix_seconds":expiry})
        };
        (StatusCode::ACCEPTED, Json(data))
    })).route("/api/v1/diagnostics/exports/{id}", get(|Path(id): Path<String>, headers: http::HeaderMap| async move {
        assert_eq!(id, "e1".repeat(32));
        assert_eq!(headers[header::AUTHORIZATION], "Bearer same-device-bearer");
        assert_eq!(headers[header::ACCEPT], "application/zip");
        ([(header::CONTENT_TYPE, "application/zip")], ARCHIVE)
    }))
}
