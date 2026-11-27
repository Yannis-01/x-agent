//! 使用临时数据库验证设备绑定、范围和重启失效。

use codeagent_plugin_session_management::storage::SqliteStore;
use core_bootstrap::device_credentials::{CredentialError, TokenScope};
use core_bootstrap::{BuiltinPersistencePhase, LocalService, builtin_persistence_status};
use rusqlite::Connection;
use std::time::Duration;

const TTL: Duration = Duration::from_secs(300);

#[tokio::test]
async fn exported_device_credentials_keep_the_service_lock_until_the_last_clone_drops() {
    let data = tempfile::tempdir().unwrap();
    let service = LocalService::open(data.path(), "127.0.0.1:0".parse().unwrap(), "launcher")
        .await
        .unwrap();
    let credentials = service.device_credentials().unwrap();
    credentials
        .register_device("d", "local-user", "keychain:lease-test")
        .unwrap();
    let token = credentials
        .issue_token("d", &[TokenScope::Read], TTL)
        .unwrap();
    let last = credentials.clone();
    drop(service);

    assert_eq!(
        builtin_persistence_status(data.path()).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            match credentials.authenticate(token.expose_secret(), TokenScope::Read) {
                Err(CredentialError::ServiceUnavailable) => break,
                Ok(Some(_)) => tokio::task::yield_now().await,
                result => panic!("unexpected credential state {result:?}"),
            }
        }
    })
    .await
    .expect("exported credentials retired after service drop");
    assert!(matches!(
        credentials.register_device("other", "local-user", "keychain:other"),
        Err(CredentialError::ServiceUnavailable)
    ));
    drop(credentials);
    assert_eq!(
        builtin_persistence_status(data.path()).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    drop(last);
    let unlocked = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            match builtin_persistence_status(data.path()) {
                Ok(status) => break status,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    tokio::task::yield_now().await;
                }
                Err(error) => panic!("unexpected persistence status error: {error}"),
            }
        }
    })
    .await
    .expect("instance lock released after native runtime cleanup");
    assert_eq!(unlocked.phase, BuiltinPersistencePhase::Enabled);
}

#[test]
fn token_is_bound_to_device_owner_scope_and_only_the_digest_is_stored() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("devices.sqlite");
    let credentials = codeagent_plugin_identity_and_credentials::create_credentials(
        SqliteStore::open(&path).unwrap(),
    )
    .unwrap();
    credentials
        .register_device("browser", "owner-1", "keychain:registration")
        .unwrap();
    let first = credentials
        .issue_token("browser", &[TokenScope::Read], TTL)
        .unwrap();
    let second = credentials
        .issue_token("browser", &[TokenScope::Read], TTL)
        .unwrap();
    let secret = first.expose_secret();
    assert_ne!(secret, second.expose_secret());
    let principal = credentials
        .authenticate(secret, TokenScope::Read)
        .unwrap()
        .unwrap();
    assert_eq!(principal.device_id, "browser");
    assert_eq!(principal.owner_id, "owner-1");
    assert_eq!(principal.token_id, first.token_id);
    assert_eq!(principal.scopes, [TokenScope::Read]);
    assert!(
        credentials
            .authenticate(secret, TokenScope::Write)
            .unwrap()
            .is_none()
    );
    assert!(!format!("{first:?}").contains(secret));

    let database = Connection::open(path).unwrap();
    let (stored_hash, device_id, issued_at, expires_at): (String, String, i64, i64) = database
        .query_row(
            "SELECT token_hash, device_id, unixepoch(issued_at), unixepoch(expires_at)
             FROM access_tokens WHERE token_id = ?1",
            [&first.token_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap();
    assert_ne!(stored_hash, secret);
    assert_eq!(stored_hash.len(), 64);
    assert_eq!(device_id, "browser");
    assert_eq!(expires_at - issued_at, TTL.as_secs() as i64);
    assert_eq!(first.expires_at, expires_at);
    assert!(
        credentials
            .authenticate(&stored_hash, TokenScope::Read)
            .unwrap()
            .is_none()
    );
}

#[test]
fn revocation_is_durable_and_a_new_process_epoch_rejects_old_tokens() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("devices.sqlite");
    let credentials = codeagent_plugin_identity_and_credentials::create_credentials(
        SqliteStore::open(&path).unwrap(),
    )
    .unwrap();
    credentials
        .register_device("desktop", "owner-1", "keychain:desktop")
        .unwrap();
    let first = credentials
        .issue_token("desktop", &[TokenScope::Read], TTL)
        .unwrap();
    let second = credentials
        .issue_token("desktop", &[TokenScope::Write], TTL)
        .unwrap();

    assert!(credentials.revoke_token(&first.token_id).unwrap());
    assert!(!credentials.revoke_token(&first.token_id).unwrap());
    assert!(
        credentials
            .authenticate(first.expose_secret(), TokenScope::Read)
            .unwrap()
            .is_none()
    );
    assert!(
        credentials
            .clone()
            .authenticate(second.expose_secret(), TokenScope::Write)
            .unwrap()
            .is_some()
    );

    drop(credentials);
    let reopened = codeagent_plugin_identity_and_credentials::create_credentials(
        SqliteStore::open(&path).unwrap(),
    )
    .unwrap();
    assert!(
        reopened
            .authenticate(second.expose_secret(), TokenScope::Write)
            .unwrap()
            .is_none()
    );
    let fresh = reopened
        .issue_token("desktop", &[TokenScope::Write], TTL)
        .unwrap();
    assert!(
        reopened
            .authenticate(fresh.expose_secret(), TokenScope::Write)
            .unwrap()
            .is_some()
    );
    assert!(reopened.revoke_device("desktop").unwrap());
    assert!(
        reopened
            .authenticate(fresh.expose_secret(), TokenScope::Write)
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        reopened.issue_token("desktop", &[TokenScope::Write], TTL),
        Err(CredentialError::DeviceUnavailable)
    ));
    assert!(matches!(
        reopened.register_device("desktop", "owner-1", "keychain:desktop"),
        Err(CredentialError::DeviceUnavailable)
    ));
}

#[test]
fn invalid_registration_or_issuance_leaves_no_new_access_token() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("devices.sqlite");
    let credentials = codeagent_plugin_identity_and_credentials::create_credentials(
        SqliteStore::open(&path).unwrap(),
    )
    .unwrap();
    assert!(
        credentials
            .register_device("", "owner-1", "keychain:desktop")
            .is_err()
    );
    credentials
        .register_device("desktop", "owner-1", "keychain:desktop")
        .unwrap();
    credentials
        .register_device("desktop", "owner-1", "keychain:desktop")
        .unwrap();
    assert!(
        credentials
            .register_device("desktop", "owner-2", "keychain:desktop")
            .is_err()
    );
    assert!(
        credentials
            .issue_token("unregistered", &[TokenScope::Read], TTL)
            .is_err()
    );
    assert!(credentials.issue_token("desktop", &[], TTL).is_err());
    assert!(
        credentials
            .issue_token("desktop", &[TokenScope::Read], Duration::ZERO)
            .is_err()
    );
    assert!(
        credentials
            .issue_token("desktop", &[TokenScope::Read], Duration::from_secs(86_400))
            .is_err()
    );
    assert!(
        credentials
            .authenticate("invalid-token", TokenScope::Read)
            .unwrap()
            .is_none()
    );
    let database = Connection::open(path).unwrap();
    database
        .execute_batch(
            "CREATE TRIGGER fail_access_token BEFORE INSERT ON access_tokens
         BEGIN SELECT RAISE(ABORT, 'simulated write error'); END;",
        )
        .unwrap();
    assert!(matches!(
        credentials.issue_token("desktop", &[TokenScope::Read], TTL),
        Err(CredentialError::Storage(_))
    ));
    let count: u32 = database
        .query_row("SELECT COUNT(*) FROM access_tokens", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 0);
}

#[test]
fn failed_device_revocation_preserves_prior_identity_binding() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("devices.sqlite");
    let credentials = codeagent_plugin_identity_and_credentials::create_credentials(
        SqliteStore::open(&path).unwrap(),
    )
    .unwrap();
    credentials
        .register_device("desktop", "owner-1", "keychain:desktop")
        .unwrap();
    let token = credentials
        .issue_token("desktop", &[TokenScope::Write, TokenScope::Read], TTL)
        .unwrap();
    let database = Connection::open(path).unwrap();
    database
        .execute_batch(
            "CREATE TRIGGER fail_token_revocation BEFORE UPDATE ON access_tokens
             BEGIN SELECT RAISE(ABORT, 'simulated write error'); END;",
        )
        .unwrap();
    assert!(matches!(
        credentials.revoke_device("desktop"),
        Err(CredentialError::Storage(_))
    ));
    assert!(
        credentials
            .authenticate(token.expose_secret(), TokenScope::Read)
            .unwrap()
            .is_some()
    );

    database
        .execute_batch("DROP TRIGGER fail_token_revocation")
        .unwrap();
    assert!(credentials.revoke_device("desktop").unwrap());
    let revoked_token_count: u32 = database
        .query_row(
            "SELECT COUNT(*) FROM access_tokens WHERE device_id = 'desktop' AND revoked_at IS NOT NULL",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(revoked_token_count, 1);
}

#[test]
fn unknown_scope_from_storage_does_not_authorize_a_request() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("devices.sqlite");
    let credentials = codeagent_plugin_identity_and_credentials::create_credentials(
        SqliteStore::open(&path).unwrap(),
    )
    .unwrap();
    credentials
        .register_device("desktop", "owner-1", "keychain:desktop")
        .unwrap();
    let token = credentials
        .issue_token("desktop", &[TokenScope::Read], TTL)
        .unwrap();
    let database = Connection::open(path).unwrap();
    database
        .execute(
            "UPDATE access_tokens SET scopes_json = ?1 WHERE token_id = ?2",
            [r#"["read", "unknown"]"#, &token.token_id],
        )
        .unwrap();
    assert!(
        credentials
            .authenticate(token.expose_secret(), TokenScope::Read)
            .unwrap()
            .is_none()
    );
}

#[test]
fn invalid_revoke_timestamp_cannot_report_success() {
    let store = SqliteStore::open_in_memory().unwrap();
    let credentials =
        codeagent_plugin_identity_and_credentials::create_credentials(store.clone()).unwrap();
    credentials
        .register_device("desktop", "owner-1", "keychain:desktop")
        .unwrap();
    assert!(store.revoke_device_identity("desktop", i64::MAX).is_err());
    assert!(credentials.revoke_device("desktop").unwrap());
}
