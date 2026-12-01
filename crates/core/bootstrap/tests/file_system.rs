use core_bootstrap::LocalService;
use core_contracts::{
    CallContext, SessionId,
    config::Profile,
    fs::{FsErrorCode, FsMutationOwner},
};
use std::{
    path::Path,
    time::{Duration, Instant},
};

#[allow(dead_code)]
#[path = "../../../../apps/server/tests/support/recovery_http.rs"]
mod http;

fn owner(context: &CallContext) -> FsMutationOwner {
    FsMutationOwner {
        session_id: context
            .session_id
            .clone()
            .unwrap_or_else(|| SessionId::new("")),
        subject_id: context.subject_id.clone(),
        workspace_id: context.workspace_id.clone(),
    }
}

#[tokio::test]
async fn startup_profile_composes_authority_provider_and_read_before_write_for_a_session() {
    let workspace = tempfile::tempdir().unwrap();
    let service_data = tempfile::tempdir().unwrap();
    std::fs::write(workspace.path().join("note.txt"), "before").unwrap();
    let root = serde_json::to_string(workspace.path()).unwrap();
    let yaml = format!(
        r#"
fs:
  cwd: {root}
security:
  file_access:
    workspaces:
      default:
        mode: workspace_write
        writable_roots: [{root}]
"#
    );
    let profile = Profile::from_yaml("filesystem profile", &yaml).unwrap();
    let service = LocalService::open_with_profile(
        &service_data.path().canonicalize().unwrap(),
        "127.0.0.1:0".parse().unwrap(),
        http::TOKEN,
        &profile,
    )
    .await
    .unwrap();
    let files = service
        .file_system()
        .expect("ready startup mounted the filesystem");
    let address = service.local_addr().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));
    let created = http::request(
        address,
        "POST",
        "/api/v1/sessions",
        r#"{"session_id":"session"}"#,
    )
    .await;
    assert!(created.starts_with("HTTP/1.1 201"), "{created}");
    let mut call = CallContext::new(
        "request".into(),
        "trace".into(),
        Instant::now() + Duration::from_secs(10),
        "owner".into(),
    );
    call.session_id = Some("session".into());
    call.workspace_id = Some("default".into());
    let signal = call.cancellation_token.clone();
    let owner = owner(&call);
    let path = Path::new("note.txt");
    let target = files.resolve(path, None, &signal).await.unwrap();

    assert_eq!(
        files
            .write_text_for(&owner, &target, "after", None, Some(&call), &signal)
            .await
            .unwrap_err()
            .code,
        FsErrorCode::NotObserved
    );
    assert_eq!(
        files
            .read_text_for(&owner, &target, &signal)
            .await
            .unwrap()
            .text,
        "before"
    );
    files
        .write_text_for(&owner, &target, "after", None, Some(&call), &signal)
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(workspace.path().join(path)).unwrap(),
        "after"
    );

    let session =
        http::json_body(&http::request(address, "GET", "/api/v1/sessions/session", "").await);
    let archived = http::request(address, "POST", "/api/v1/sessions/session/archive", &serde_json::json!({
        "request_id": "archive", "idempotency_key": "archive", "state_version": session["state_version"],
    }).to_string()).await;
    let archived = http::json_body(&archived);
    let restored = http::request(address, "POST", "/api/v1/sessions/session/restore", &serde_json::json!({
        "request_id": "restore", "idempotency_key": "restore", "state_version": archived["state_version"],
    }).to_string()).await;
    assert_eq!(http::json_body(&restored)["state"], "Active");
    assert_eq!(
        files
            .write_text_for(&owner, &target, "new", None, Some(&call), &signal)
            .await
            .unwrap_err()
            .code,
        FsErrorCode::NotObserved
    );

    call.workspace_id = Some("unknown".into());
    let outside = files
        .resolve(Path::new("new.txt"), None, &signal)
        .await
        .unwrap();
    let outsider = FsMutationOwner::from_call(&call).unwrap();
    assert_eq!(
        files
            .write_text_for(&outsider, &outside, "other", None, Some(&call), &signal)
            .await
            .unwrap_err()
            .code,
        FsErrorCode::AccessDenied
    );
    assert!(!workspace.path().join("new.txt").exists());

    stop.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(10), server)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(
        files
            .read_text_for(&owner, &target, &signal)
            .await
            .unwrap_err()
            .code,
        FsErrorCode::Unavailable
    );
}
