//! 在候选 Worker 的认证连接上执行有界、只读的状态转换。

use super::{ReadOnlyRemote, RemoteError, RemoteState, status_category, wire};
use sha2::{Digest, Sha256};
use std::{
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    sync::TryAcquireError,
    time::{Instant, timeout_at},
};
use tonic::Request;

const MAX_STATE_BYTES: usize = 64 * 1024;
const MAX_DURATION: Duration = Duration::from_secs(10);

pub use core_runtime_services::worker_host::{MigratedWorkerState, WorkerStateMigration};

pub(super) struct MigrationBinding {
    pub(super) package_digest: String,
    pub(super) schema_digest: String,
    used: AtomicBool,
    pub(super) restore_used: AtomicBool,
    pub(super) restored_revision: OnceLock<u64>,
}

impl ReadOnlyRemote {
    /// 只有启动器从同一个已验证签名包派生这两个目标字段。
    pub fn with_state_migration(
        mut self,
        package_digest: String,
        schema_digest: String,
    ) -> Result<Self, RemoteError> {
        if self.migration.is_some()
            || !valid_digest(&package_digest)
            || !valid_digest(&schema_digest)
        {
            return Err(RemoteError::InvalidReply);
        }
        let binding = Arc::new(MigrationBinding {
            package_digest,
            schema_digest,
            used: AtomicBool::new(false),
            restore_used: AtomicBool::new(false),
            restored_revision: OnceLock::new(),
        });
        self.state
            .migration
            .set(binding.clone())
            .map_err(|_| RemoteError::PermissionDenied)?;
        self.migration = Some(binding);
        Ok(self)
    }

    /// 只转换字节。拒绝未声明迁移的连接；任何不完整传输都撤下该候选。
    pub async fn migrate_state(
        &self,
        source: WorkerStateMigration<'_>,
        deadline: Instant,
    ) -> Result<MigratedWorkerState, RemoteError> {
        self.in_generation(self.migrate_state_owned(source, deadline))
            .await
    }

    async fn migrate_state_owned(
        &self,
        source: WorkerStateMigration<'_>,
        deadline: Instant,
    ) -> Result<MigratedWorkerState, RemoteError> {
        let target = self
            .migration
            .as_ref()
            .ok_or(RemoteError::PermissionDenied)?;
        if !valid_identity(source.request_id)
            || !valid_identity(source.from_version)
            || source.from_version == self.plugin_version
            || source.source_package_digest == target.package_digest
            || !valid_digest(source.source_package_digest)
            || !valid_digest(source.source_schema_digest)
        {
            return Err(RemoteError::InvalidReply);
        }
        verify_body(source.state, source.state_digest)?;
        let now = Instant::now();
        let deadline = deadline.min(now + self.max_duration.min(MAX_DURATION));
        if deadline <= now {
            return Err(RemoteError::Timeout);
        }
        let deadline_unix_ms = SystemTime::now()
            .checked_add(deadline - now)
            .and_then(|value| value.duration_since(UNIX_EPOCH).ok())
            .and_then(|value| i64::try_from(value.as_millis()).ok())
            .ok_or(RemoteError::Timeout)?;
        let _permit =
            self.state
                .permits
                .clone()
                .try_acquire_owned()
                .map_err(|error| match error {
                    TryAcquireError::Closed => RemoteError::Unavailable,
                    TryAcquireError::NoPermits => RemoteError::ResourceExhausted,
                })?;
        if target.used.swap(true, Ordering::AcqRel) {
            return Err(RemoteError::PermissionDenied);
        }
        // MigrateState 无取消标记。撤回 Future、超时或回复异常时直接让监督器回收候选。
        let mut lease = MigrationLease(Some(self.state.clone()));
        let mut client = self.client.clone();
        let mut request = Request::new(wire::StateMigrationRequest {
            plugin_id: self.plugin_id.clone(),
            from_version: source.from_version.to_owned(),
            to_version: self.plugin_version.clone(),
            state_digest: source.state_digest.to_owned(),
            deadline_unix_ms,
            request_id: Some(source.request_id.to_owned()),
            input_state: Some(source.state.to_vec()),
            candidate_schema_digest: Some(target.schema_digest.clone()),
            candidate_package_digest: Some(target.package_digest.clone()),
            source_schema_digest: Some(source.source_schema_digest.to_owned()),
            source_package_digest: Some(source.source_package_digest.to_owned()),
        });
        request.set_timeout(deadline - now);
        let response = timeout_at(deadline, client.migrate_state(request))
            .await
            .map_err(|_| RemoteError::Timeout)?
            .map_err(status_category)?
            .into_inner();
        let result = verify_response(response, source.request_id, target)?;
        lease.0 = None;
        Ok(result)
    }
}

pub(super) struct MigrationLease(pub(super) Option<Arc<RemoteState>>);

impl Drop for MigrationLease {
    fn drop(&mut self) {
        if let Some(state) = self.0.take() {
            state.disconnect();
        }
    }
}

fn verify_response(
    reply: wire::StateMigrationResponse,
    id: &str,
    target: &MigrationBinding,
) -> Result<MigratedWorkerState, RemoteError> {
    if !reply.migrated
        || reply.error.is_some()
        || reply.request_id.as_deref() != Some(id)
        || reply.candidate_package_digest.as_deref() != Some(target.package_digest.as_str())
        || reply.candidate_schema_digest.as_deref() != Some(target.schema_digest.as_str())
    {
        return Err(RemoteError::InvalidReply);
    }
    let state = reply.output_state.ok_or(RemoteError::InvalidReply)?;
    verify_body(&state, &reply.state_digest)?;
    Ok(MigratedWorkerState {
        state,
        state_digest: reply.state_digest,
    })
}

pub(super) fn verify_body(state: &[u8], digest: &str) -> Result<(), RemoteError> {
    if state.len() > MAX_STATE_BYTES {
        return Err(RemoteError::ResourceExhausted);
    }
    if !valid_digest(digest)
        || format!("{:x}", Sha256::digest(state)) != digest
        || serde_json::from_slice::<serde_json::Value>(state).is_err()
    {
        return Err(RemoteError::InvalidReply);
    }
    Ok(())
}

fn valid_identity(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.' | b'+' | b':')
        })
}

fn valid_digest(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}
