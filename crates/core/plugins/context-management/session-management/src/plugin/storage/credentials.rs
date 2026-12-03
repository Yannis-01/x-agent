use crate::storage::SqliteStore;
use identity_and_credentials_contracts::identity::*;
use std::sync::Arc;
pub(super) struct ManagedCredentialStore {
    pub store: SqliteStore,
    pub gate: Arc<super::StoreGeneration>,
}
impl DeviceCredentialStore for ManagedCredentialStore {
    fn device_binding_revoked(
        &self,
        device_id: &str,
        owner_id: &str,
        keychain_reference: &str,
    ) -> Result<bool, CredentialStoreError> {
        let _activity = self.gate.enter().ok_or_else(|| {
            CredentialStoreError(Box::new(std::io::Error::other(
                "credential store generation closed",
            )))
        })?;
        self.store
            .device_binding_revoked(device_id, owner_id, keychain_reference)
            .map_err(|error| CredentialStoreError(Box::new(error)))
    }
    fn register_device_identity(
        &self,
        device_id: &str,
        owner_id: &str,
        keychain_reference: &str,
        now: i64,
    ) -> Result<bool, CredentialStoreError> {
        let _activity = self.gate.enter().ok_or_else(|| {
            CredentialStoreError(Box::new(std::io::Error::other(
                "credential store generation closed",
            )))
        })?;
        self.store
            .register_device_identity(device_id, owner_id, keychain_reference, now)
            .map_err(|error| CredentialStoreError(Box::new(error)))
    }
    fn insert_device_token(&self, token: NewDeviceToken<'_>) -> Result<bool, CredentialStoreError> {
        let _activity = self.gate.enter().ok_or_else(|| {
            CredentialStoreError(Box::new(std::io::Error::other(
                "credential store generation closed",
            )))
        })?;
        self.store
            .insert_device_token(token)
            .map_err(|error| CredentialStoreError(Box::new(error)))
    }
    fn find_active_device_token(
        &self,
        token_hash: &str,
        instance_epoch: &str,
        now: i64,
    ) -> Result<Option<StoredDevicePrincipal>, CredentialStoreError> {
        let _activity = self.gate.enter().ok_or_else(|| {
            CredentialStoreError(Box::new(std::io::Error::other(
                "credential store generation closed",
            )))
        })?;
        self.store
            .find_active_device_token(token_hash, instance_epoch, now)
            .map_err(|error| CredentialStoreError(Box::new(error)))
    }
    fn revoke_device_token(
        &self,
        token_id: &str,
        instance_epoch: &str,
        now: i64,
    ) -> Result<bool, CredentialStoreError> {
        let _activity = self.gate.enter().ok_or_else(|| {
            CredentialStoreError(Box::new(std::io::Error::other(
                "credential store generation closed",
            )))
        })?;
        self.store
            .revoke_device_token(token_id, instance_epoch, now)
            .map_err(|error| CredentialStoreError(Box::new(error)))
    }
    fn revoke_owned_device_identity(
        &self,
        device_id: &str,
        owner_id: Option<&str>,
        now: i64,
    ) -> Result<bool, CredentialStoreError> {
        let _activity = self.gate.enter().ok_or_else(|| {
            CredentialStoreError(Box::new(std::io::Error::other(
                "credential store generation closed",
            )))
        })?;
        self.store
            .revoke_owned_device_identity(device_id, owner_id, now)
            .map_err(|error| CredentialStoreError(Box::new(error)))
    }
}
