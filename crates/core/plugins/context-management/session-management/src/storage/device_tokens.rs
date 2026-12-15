//! 已注册设备、令牌摘要和撤销状态。

use crate::storage::{SqliteStore, StorageError, StorageResult};
use rusqlite::{OptionalExtension, params};

// SQLite 的 UTC 日期函数只支持到 9999 年末，越界会生成 NULL。
const MAX_UNIX_TIME: i64 = 253_402_300_799;

pub use identity_and_credentials_contracts::identity::{NewDeviceToken, StoredDevicePrincipal};

impl SqliteStore {
    /// Check revocation of the original grant for already admitted work.
    /// Rotation and expiry prevent new requests but do not revoke a running
    /// task. A missing grant, revoked token or revoked device fails closed.
    pub fn admitted_device_active(&self, owner: &str, digest: &str) -> StorageResult<bool> {
        self.with_read_connection(|connection|{
            Ok(connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM access_tokens t JOIN devices d ON d.device_id=t.device_id
                 WHERE d.owner_id=? AND t.token_hash=? AND t.revoked_at IS NULL AND d.revoked_at IS NULL)",
                params![owner,digest],|row|row.get(0))?)
        })
    }

    pub fn device_binding_revoked(
        &self,
        device_id: &str,
        owner_id: &str,
        keychain_reference: &str,
    ) -> StorageResult<bool> {
        self.with_read_connection(|connection| {
            Ok(connection.query_row(
                "SELECT EXISTS (
                     SELECT 1 FROM devices
                     WHERE device_id = ?1 AND owner_id = ?2 AND keychain_reference = ?3
                       AND revoked_at IS NOT NULL
                 )",
                params![device_id, owner_id, keychain_reference],
                |row| row.get(0),
            )?)
        })
    }

    /// 注册以设备标识去重，已有绑定只能按相同值重试。
    pub fn register_device_identity(
        &self,
        device_id: &str,
        owner_id: &str,
        keychain_reference: &str,
        now: i64,
    ) -> StorageResult<bool> {
        require_unix_time(now)?;
        self.with_transaction(|transaction| {
            transaction.execute(
                "INSERT INTO devices (device_id, owner_id, keychain_reference, registered_at)
                 VALUES (?1, ?2, ?3, strftime('%Y-%m-%dT%H:%M:%SZ', ?4, 'unixepoch'))
                 ON CONFLICT(device_id) DO NOTHING",
                params![device_id, owner_id, keychain_reference, now],
            )?;
            Ok(transaction.query_row(
                "SELECT EXISTS (
                     SELECT 1 FROM devices
                     WHERE device_id = ?1 AND owner_id = ?2 AND keychain_reference = ?3
                       AND revoked_at IS NULL
                 )",
                params![device_id, owner_id, keychain_reference],
                |row| row.get(0),
            )?)
        })
    }

    /// 签发仅对仍有效的设备成功，避免读后写与设备撤销之间产生竞态。
    pub fn insert_device_token(&self, token: NewDeviceToken<'_>) -> StorageResult<bool> {
        require_unix_time(token.issued_at)?;
        require_unix_time(token.expires_at)?;
        if token.expires_at <= token.issued_at {
            return Err(StorageError::Conflict(
                "device token expiry must follow issuance".into(),
            ));
        }
        self.with_connection(|connection| {
            Ok(connection.execute(
                "INSERT INTO access_tokens
                 (token_id, token_hash, device_id, instance_epoch, scopes_json, issued_at, expires_at)
                 SELECT ?1, ?2, device_id, ?4, ?5,
                        strftime('%Y-%m-%dT%H:%M:%SZ', ?6, 'unixepoch'),
                        strftime('%Y-%m-%dT%H:%M:%SZ', ?7, 'unixepoch')
                 FROM devices
                 WHERE device_id = ?3 AND revoked_at IS NULL AND unixepoch(registered_at) <= ?6",
                params![
                    token.token_id,
                    token.token_hash,
                    token.device_id,
                    token.instance_epoch,
                    token.scopes_json,
                    token.issued_at,
                    token.expires_at,
                ],
            )? == 1)
        })
    }

    /// 使用固定长度的摘要查找身份，在同一查询中检查启动批次、有效期以及两级撤销。
    pub fn find_active_device_token(
        &self,
        token_hash: &str,
        instance_epoch: &str,
        now: i64,
    ) -> StorageResult<Option<StoredDevicePrincipal>> {
        self.with_read_connection(|connection| {
            Ok(connection
                .query_row(
                    "SELECT t.token_id, t.device_id, d.owner_id, t.scopes_json,
                            unixepoch(t.expires_at)
                     FROM access_tokens t JOIN devices d ON d.device_id = t.device_id
                     WHERE t.token_hash = ?1 AND t.instance_epoch = ?2
                       AND t.revoked_at IS NULL AND d.revoked_at IS NULL
                       AND unixepoch(d.registered_at) <= ?3
                       AND unixepoch(t.issued_at) <= ?3 AND unixepoch(t.expires_at) > ?3",
                    params![token_hash, instance_epoch, now],
                    |row| {
                        Ok(StoredDevicePrincipal {
                            token_id: row.get(0)?,
                            device_id: row.get(1)?,
                            owner_id: row.get(2)?,
                            scopes_json: row.get(3)?,
                            expires_at: row.get(4)?,
                        })
                    },
                )
                .optional()?)
        })
    }

    pub fn revoke_device_token(
        &self,
        token_id: &str,
        instance_epoch: &str,
        now: i64,
    ) -> StorageResult<bool> {
        require_unix_time(now)?;
        self.with_durable_transaction(|transaction| {
            Ok(transaction.execute(
                "UPDATE access_tokens
                 SET revoked_at = strftime('%Y-%m-%dT%H:%M:%SZ', ?3, 'unixepoch')
                 WHERE token_id = ?1 AND instance_epoch = ?2 AND revoked_at IS NULL",
                params![token_id, instance_epoch, now],
            )? == 1)
        })
    }

    /// 原子关闭设备并标记全部未撤销令牌，保留已发生撤销的历史时间。
    pub fn revoke_device_identity(&self, device_id: &str, now: i64) -> StorageResult<bool> {
        self.revoke_owned_device_identity(device_id, None, now)
    }

    /// HTTP 单用户管理入口在撤销事务中同时验证目标设备的主体。
    pub fn revoke_owned_device_identity(
        &self,
        device_id: &str,
        owner_id: Option<&str>,
        now: i64,
    ) -> StorageResult<bool> {
        require_unix_time(now)?;
        self.with_durable_transaction(|transaction| {
            let affected = transaction.execute(
                "UPDATE devices
                 SET revoked_at = strftime('%Y-%m-%dT%H:%M:%SZ', ?2, 'unixepoch')
                 WHERE device_id = ?1 AND revoked_at IS NULL
                   AND (?3 IS NULL OR owner_id = ?3)",
                params![device_id, now, owner_id],
            )?;
            if affected != 0 {
                transaction.execute(
                    "UPDATE access_tokens
                     SET revoked_at = strftime('%Y-%m-%dT%H:%M:%SZ', ?2, 'unixepoch')
                     WHERE device_id = ?1 AND revoked_at IS NULL",
                    params![device_id, now],
                )?;
                crate::storage::notifications::publish_device_revocation(
                    transaction,
                    device_id,
                    now,
                )?;
            }
            Ok(affected == 1)
        })
    }
}

fn require_unix_time(timestamp: i64) -> StorageResult<()> {
    if (0..=MAX_UNIX_TIME).contains(&timestamp) {
        return Ok(());
    }
    Err(StorageError::Conflict(
        "device credential time is out of range".into(),
    ))
}

use identity_and_credentials_contracts::identity::{CredentialStoreError, DeviceCredentialStore};
impl DeviceCredentialStore for SqliteStore {
    fn device_binding_revoked(
        &self,
        device_id: &str,
        owner_id: &str,
        keychain_reference: &str,
    ) -> Result<bool, CredentialStoreError> {
        self.device_binding_revoked(device_id, owner_id, keychain_reference)
            .map_err(|error| CredentialStoreError(Box::new(error)))
    }
    fn register_device_identity(
        &self,
        device_id: &str,
        owner_id: &str,
        keychain_reference: &str,
        now: i64,
    ) -> Result<bool, CredentialStoreError> {
        self.register_device_identity(device_id, owner_id, keychain_reference, now)
            .map_err(|error| CredentialStoreError(Box::new(error)))
    }
    fn insert_device_token(&self, token: NewDeviceToken<'_>) -> Result<bool, CredentialStoreError> {
        self.insert_device_token(token)
            .map_err(|error| CredentialStoreError(Box::new(error)))
    }
    fn find_active_device_token(
        &self,
        token_hash: &str,
        instance_epoch: &str,
        now: i64,
    ) -> Result<Option<StoredDevicePrincipal>, CredentialStoreError> {
        self.find_active_device_token(token_hash, instance_epoch, now)
            .map_err(|error| CredentialStoreError(Box::new(error)))
    }
    fn revoke_device_token(
        &self,
        token_id: &str,
        instance_epoch: &str,
        now: i64,
    ) -> Result<bool, CredentialStoreError> {
        self.revoke_device_token(token_id, instance_epoch, now)
            .map_err(|error| CredentialStoreError(Box::new(error)))
    }
    fn revoke_owned_device_identity(
        &self,
        device_id: &str,
        owner_id: Option<&str>,
        now: i64,
    ) -> Result<bool, CredentialStoreError> {
        self.revoke_owned_device_identity(device_id, owner_id, now)
            .map_err(|error| CredentialStoreError(Box::new(error)))
    }
}
