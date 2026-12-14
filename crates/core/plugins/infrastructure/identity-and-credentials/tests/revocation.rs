use std::time::Duration;

use codeagent_plugin_identity_and_credentials::{
    CredentialError, LocalDeviceRevocationError, TokenScope, create_credentials,
    revoke_local_device,
};
use codeagent_plugin_session_management::storage::SqliteStore;

#[test]
fn confirmation_precedes_service_availability() {
    assert!(matches!(
        revoke_local_device(None, "device", false),
        Err(LocalDeviceRevocationError::ConfirmationRequired)
    ));
    assert!(matches!(
        revoke_local_device(None, "device", true),
        Err(LocalDeviceRevocationError::Credential(
            CredentialError::ServiceUnavailable
        ))
    ));
}

#[test]
fn only_confirmed_local_revocation_changes_credentials_and_notifies_once() {
    let credentials = create_credentials(SqliteStore::open_in_memory().unwrap()).unwrap();
    credentials
        .register_device("local", "local-user", "keychain:local")
        .unwrap();
    credentials
        .register_device("other", "other-user", "keychain:other")
        .unwrap();
    let local = credentials
        .issue_token("local", &[TokenScope::Read], Duration::from_secs(60))
        .unwrap();
    let other = credentials
        .issue_token("other", &[TokenScope::Read], Duration::from_secs(60))
        .unwrap();
    let mut revocations = credentials.revocations();
    assert!(matches!(
        revoke_local_device(Some(&credentials), "local", false),
        Err(LocalDeviceRevocationError::ConfirmationRequired)
    ));
    assert!(matches!(
        revoke_local_device(Some(&credentials), "", true),
        Err(LocalDeviceRevocationError::Credential(
            CredentialError::InvalidDevice
        ))
    ));
    revoke_local_device(Some(&credentials), "other", true).unwrap();
    assert!(!revocations.has_changed().unwrap());
    for token in [&local, &other] {
        assert!(
            credentials
                .authenticate(token.expose_secret(), TokenScope::Read)
                .unwrap()
                .is_some()
        );
    }
    revoke_local_device(Some(&credentials), "local", true).unwrap();
    assert!(revocations.has_changed().unwrap());
    revocations.borrow_and_update();
    assert!(
        credentials
            .authenticate(local.expose_secret(), TokenScope::Read)
            .unwrap()
            .is_none()
    );
    for device in ["local", "missing"] {
        revoke_local_device(Some(&credentials), device, true).unwrap();
    }
    assert!(!revocations.has_changed().unwrap());
}
