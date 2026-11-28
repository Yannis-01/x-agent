use super::*;
use codeagent_plugin_session_management::storage::SqliteStore;
use std::{sync::Arc, time::Duration};
#[tokio::test]
async fn managed_credentials_revoke_and_retire_on_the_real_identification_path() {
    use crate::{ServerState, service::builtin_runtime::BuiltinRuntime};
    use axum::http::{HeaderMap, header};
    use codeagent_plugin_session_management::storage::SqliteStoragePlugin;
    use cordis_rs::Service;

    let mut runtime = BuiltinRuntime::new();
    let storage = SqliteStore::open_in_memory().unwrap();
    runtime
        .mount_service::<_, SqliteStore>(SqliteStoragePlugin, storage.clone())
        .await
        .unwrap();
    let instance = Arc::new(tempfile::tempfile().unwrap());
    let service = runtime
        .mount_service::<_, DeviceCredentials>(DeviceCredentialsPlugin, instance.clone())
        .await
        .unwrap();
    service
        .register_device("d", "local-user", "keychain:d")
        .unwrap();
    let ttl = Duration::from_secs(60);
    let token = service
        .issue_token(
            "d",
            &[TokenScope::Read, TokenScope::Write, TokenScope::Bootstrap],
            ttl,
        )
        .unwrap();
    let read = service.issue_token("d", &[TokenScope::Read], ttl).unwrap();
    let revoke = service.issue_token("d", &[TokenScope::Read], ttl).unwrap();
    let nonce = service
        .issue_browser_nonce(
            token.expose_secret(),
            "http://127.0.0.1:8080",
            &[TokenScope::Read],
            ttl,
        )
        .unwrap()
        .unwrap();
    let mut headers = HeaderMap::new();
    headers.insert(
        header::AUTHORIZATION,
        format!("Bearer {}", read.expose_secret()).parse().unwrap(),
    );
    let mut state = ServerState::with_storage(storage);
    state.auth_token = Some("launcher".into());
    state.devices = Some(service.as_ref().clone());
    assert!(state.identify(&headers, TokenScope::Read).is_some());
    assert!(state.identify(&headers, TokenScope::Write).is_none());
    let proof = service.browser_csrf_proof(read.expose_secret());
    assert!(service.verify_browser_csrf(read.expose_secret(), &proof));

    let mut notices = service.revocations();
    assert!(service.revoke_token(&revoke.token_id).unwrap());
    notices.changed().await.unwrap();
    assert!(
        service
            .authenticate(revoke.expose_secret(), TokenScope::Read)
            .unwrap()
            .is_none()
    );
    runtime
        .unmount(&DeviceCredentials::NAME.into())
        .await
        .unwrap();
    assert!(notices.has_changed().unwrap());
    assert!(state.identify(&headers, TokenScope::Read).is_none());
    assert!(!service.verify_browser_csrf(read.expose_secret(), &proof));
    assert!(matches!(
        service.register_device("other", "local-user", "keychain:other"),
        Err(CredentialError::ServiceUnavailable)
    ));
    assert!(matches!(
        service.redeem_browser_nonce(nonce.expose_secret(), "d", "http://127.0.0.1:8080"),
        Err(CredentialError::ServiceUnavailable)
    ));

    let fresh = runtime
        .mount_service::<_, DeviceCredentials>(DeviceCredentialsPlugin, instance)
        .await
        .unwrap();
    assert!(
        fresh
            .authenticate(read.expose_secret(), TokenScope::Read)
            .unwrap()
            .is_none()
    );
    assert!(fresh.issue_token("d", &[TokenScope::Read], ttl).is_ok());
    runtime.shutdown().await.unwrap();
}
