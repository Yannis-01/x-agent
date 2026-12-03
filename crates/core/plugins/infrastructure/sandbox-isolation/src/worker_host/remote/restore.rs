//! 用同一认证连接将已验证的快照装入 Worker 内存，回执绑定整个选版身份。

use super::{
    ReadOnlyRemote, RemoteError,
    migration::{MigrationLease, verify_body},
    status_category, wire,
};
use std::{
    sync::atomic::Ordering,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    sync::TryAcquireError,
    time::{Instant, timeout_at},
};
use tonic::Request;

pub use core_runtime_services::worker_host::WorkerStateSnapshot;

impl ReadOnlyRemote {
    /// 每个已验签实例只接收一个快照。超时或身份回执不完整会封闭 IPC。
    pub async fn restore_state(
        &self,
        snapshot: &WorkerStateSnapshot,
        deadline: Instant,
    ) -> Result<(), RemoteError> {
        self.in_generation(self.restore_state_owned(snapshot, deadline))
            .await
    }

    async fn restore_state_owned(
        &self,
        snapshot: &WorkerStateSnapshot,
        deadline: Instant,
    ) -> Result<(), RemoteError> {
        let target = self
            .migration
            .as_ref()
            .ok_or(RemoteError::PermissionDenied)?;
        verify_body(&snapshot.state, &snapshot.state_digest)?;
        let now = Instant::now();
        let deadline = deadline.min(now + self.max_duration.min(Duration::from_secs(10)));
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
        if target.restore_used.swap(true, Ordering::AcqRel) {
            return Err(RemoteError::PermissionDenied);
        }
        let mut lease = MigrationLease(Some(self.state.clone()));
        let request_id = format!("restore:{}:{}", snapshot.revision, snapshot.state_digest);
        let mut request = Request::new(wire::StateRestoreRequest {
            request_id: request_id.clone(),
            plugin_id: self.plugin_id.clone(),
            plugin_version: self.plugin_version.clone(),
            package_digest: target.package_digest.clone(),
            schema_digest: target.schema_digest.clone(),
            activation_revision: Some(snapshot.revision),
            state_digest: snapshot.state_digest.clone(),
            state: snapshot.state.clone(),
            deadline_unix_ms,
        });
        request.set_timeout(deadline - now);
        let reply = timeout_at(deadline, self.client.clone().restore_state(request))
            .await
            .map_err(|_| RemoteError::Timeout)?
            .map_err(status_category)?
            .into_inner();
        if !reply.restored
            || reply.request_id != request_id
            || reply.plugin_id != self.plugin_id
            || reply.plugin_version != self.plugin_version
            || reply.package_digest != target.package_digest
            || reply.schema_digest != target.schema_digest
            || reply.activation_revision != Some(snapshot.revision)
            || reply.state_digest != snapshot.state_digest
        {
            return Err(RemoteError::InvalidReply);
        }
        timeout_at(
            deadline,
            super::verify_worker_health(
                &mut self.client.clone(),
                &self.protocol_version,
                &self.capabilities,
            ),
        )
        .await
        .map_err(|_| RemoteError::Timeout)??;
        target
            .restored_revision
            .set(snapshot.revision)
            .map_err(|_| RemoteError::InvalidReply)?;
        lease.0 = None;
        Ok(())
    }
}
