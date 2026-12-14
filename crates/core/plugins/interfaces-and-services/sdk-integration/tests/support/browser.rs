//! 浏览器路由测试使用的内存凭据库与会话替身。

use context_management_contracts::BoxFuture;
use context_management_contracts::session::{
    AppendMessageError, CloseReport, CreateSessionParams, CrossProjectResumeResult,
    DeleteMessageError, ExportResponse, InsertMessageError, ListSessionsParams, Message, MessageId,
    MessageRange, MessageRevision, MessageView, ReplaceMessageError, ResetMessagesError,
    RewindMessageError, SessionApi, SessionCloseReason, SessionError, SessionHandle, SessionInfo,
    SessionLogEntry, SessionResponse,
};
use context_management_contracts::transcript::AppendReceipt;
use context_management_contracts::{CancellationToken, SessionId};
use identity_and_credentials_contracts::identity::{
    CredentialStoreError, DeviceCredentialStore, NewDeviceToken, StoredDevicePrincipal,
};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Mutex,
};

/// 只实现凭据管理器实际使用的存储操作。
#[derive(Default)]
pub struct MemoryStore {
    devices: Mutex<HashMap<String, (String, String)>>,
    tokens: Mutex<HashMap<String, StoredToken>>,
}

struct StoredToken {
    principal: StoredDevicePrincipal,
    epoch: String,
}

impl DeviceCredentialStore for MemoryStore {
    fn device_binding_revoked(
        &self,
        _device_id: &str,
        _owner_id: &str,
        _keychain_reference: &str,
    ) -> Result<bool, CredentialStoreError> {
        Ok(false)
    }

    fn register_device_identity(
        &self,
        device_id: &str,
        owner_id: &str,
        keychain_reference: &str,
        _now: i64,
    ) -> Result<bool, CredentialStoreError> {
        let mut devices = self.devices.lock().unwrap();
        if let Some((registered_owner, registered_reference)) = devices.get(device_id) {
            return Ok(registered_owner == owner_id && registered_reference == keychain_reference);
        }
        devices.insert(
            device_id.to_owned(),
            (owner_id.to_owned(), keychain_reference.to_owned()),
        );
        Ok(true)
    }

    fn insert_device_token(&self, token: NewDeviceToken<'_>) -> Result<bool, CredentialStoreError> {
        let owner_id = self
            .devices
            .lock()
            .unwrap()
            .get(token.device_id)
            .map(|(owner, _)| owner.clone())
            .unwrap_or_default();
        let mut tokens = self.tokens.lock().unwrap();
        if tokens.contains_key(token.token_hash) {
            return Ok(false);
        }
        tokens.insert(
            token.token_hash.to_owned(),
            StoredToken {
                principal: StoredDevicePrincipal {
                    token_id: token.token_id.to_owned(),
                    device_id: token.device_id.to_owned(),
                    owner_id,
                    scopes_json: token.scopes_json.to_owned(),
                    expires_at: token.expires_at,
                },
                epoch: token.instance_epoch.to_owned(),
            },
        );
        Ok(true)
    }

    fn find_active_device_token(
        &self,
        token_hash: &str,
        instance_epoch: &str,
        now: i64,
    ) -> Result<Option<StoredDevicePrincipal>, CredentialStoreError> {
        let tokens = self.tokens.lock().unwrap();
        Ok(tokens.get(token_hash).and_then(|token| {
            (token.epoch == instance_epoch && token.principal.expires_at > now).then(|| {
                StoredDevicePrincipal {
                    token_id: token.principal.token_id.clone(),
                    device_id: token.principal.device_id.clone(),
                    owner_id: token.principal.owner_id.clone(),
                    scopes_json: token.principal.scopes_json.clone(),
                    expires_at: token.principal.expires_at,
                }
            })
        }))
    }

    fn revoke_device_token(
        &self,
        token_id: &str,
        _instance_epoch: &str,
        _now: i64,
    ) -> Result<bool, CredentialStoreError> {
        let mut tokens = self.tokens.lock().unwrap();
        let before = tokens.len();
        tokens.retain(|_, token| token.principal.token_id != token_id);
        Ok(tokens.len() != before)
    }

    fn revoke_owned_device_identity(
        &self,
        device_id: &str,
        owner: Option<&str>,
        _now: i64,
    ) -> Result<bool, CredentialStoreError> {
        let mut devices = self.devices.lock().unwrap();
        let removed = match owner {
            Some(owner) => devices
                .get(device_id)
                .is_some_and(|(registered, _)| registered == owner)
                && devices.remove(device_id).is_some(),
            None => devices.remove(device_id).is_some(),
        };
        let mut tokens = self.tokens.lock().unwrap();
        tokens.retain(|_, token| {
            !(token.principal.device_id == device_id
                && owner.is_none_or(|owner| token.principal.owner_id == owner))
        });
        Ok(removed)
    }
}

/// 只支持工作目录查询的会话替身；浏览器路由只用得到 `get_cwd`。
#[derive(Default)]
#[allow(dead_code)]
pub struct FakeSessionApi {
    pub sessions: Mutex<HashSet<String>>,
}

impl SessionApi for FakeSessionApi {
    fn create_session(
        &self,
        _params: CreateSessionParams,
    ) -> BoxFuture<'_, Result<SessionHandle, SessionError>> {
        unimplemented!()
    }

    fn open_session<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _cwd: Option<PathBuf>,
        _parent_session_id: Option<&'a SessionId>,
    ) -> BoxFuture<'a, Result<SessionHandle, SessionError>> {
        unimplemented!()
    }

    fn get_cwd(&self, session_id: &SessionId) -> Result<PathBuf, SessionError> {
        if self.sessions.lock().unwrap().contains(session_id.as_str()) {
            Ok(PathBuf::from("/project"))
        } else {
            Err(SessionError::NotFound)
        }
    }

    fn change_cwd(
        &self,
        _session_id: &SessionId,
        _target_dir: PathBuf,
    ) -> Result<PathBuf, SessionError> {
        unimplemented!()
    }

    fn close_session<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _reason: Option<SessionCloseReason>,
    ) -> BoxFuture<'a, Result<CloseReport, SessionError>> {
        unimplemented!()
    }

    fn delete_session<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<(), SessionError>> {
        unimplemented!()
    }

    fn list_sessions(
        &self,
        _params: ListSessionsParams,
    ) -> BoxFuture<'_, Result<Vec<SessionResponse>, SessionError>> {
        unimplemented!()
    }

    fn get_session<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<SessionResponse, SessionError>> {
        unimplemented!()
    }

    fn agentic_session_search<'a>(
        &'a self,
        _query: &'a str,
        _logs: &'a [SessionLogEntry],
        _signal: Option<CancellationToken>,
    ) -> BoxFuture<'a, Result<Vec<SessionLogEntry>, SessionError>> {
        unimplemented!()
    }

    fn check_cross_project_resume(
        &self,
        _session_id: &SessionId,
        _new_cwd: &Path,
    ) -> Result<CrossProjectResumeResult, SessionError> {
        unimplemented!()
    }

    fn export_session<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _filename: Option<&'a str>,
    ) -> BoxFuture<'a, Result<ExportResponse, SessionError>> {
        unimplemented!()
    }

    fn get_session_messages(
        &self,
        _session_id: &SessionId,
        _revision: Option<&MessageRevision>,
    ) -> Result<MessageView, SessionError> {
        unimplemented!()
    }

    fn append_message<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _message: Message,
        _expected_revision: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<AppendReceipt, AppendMessageError>> {
        unimplemented!()
    }

    fn replace_message<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _range: MessageRange,
        _messages: Vec<Message>,
        _expected_revision: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<AppendReceipt, ReplaceMessageError>> {
        unimplemented!()
    }

    fn insert_message<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _before_message_id: Option<MessageId>,
        _messages: Vec<Message>,
        _expected_revision: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<AppendReceipt, InsertMessageError>> {
        unimplemented!()
    }

    fn delete_message<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _range: MessageRange,
        _expected_revision: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<AppendReceipt, DeleteMessageError>> {
        unimplemented!()
    }

    fn rewind_message<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _message_id: MessageId,
        _expected_revision: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<AppendReceipt, RewindMessageError>> {
        unimplemented!()
    }

    fn reset_messages<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<SessionInfo, ResetMessagesError>> {
        unimplemented!()
    }
}
