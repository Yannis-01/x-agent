//! 审批检查点的到期观察状态机。
//!
//! 观察版本、已验证时限与重试节奏由本插件持有。检查点验签、应用锁和暂停事务依赖
//! 宿主的 Turn 执行状态，因此由宿主通过回调提供。

use authorization_and_approval_contracts::StoredApprovalCheckpoint;
use core_contracts::TurnId;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::time::{Duration, Instant};
use tokio::task::JoinHandle;

pub const STORAGE_RETRY_DELAY: Duration = Duration::from_secs(1);

#[derive(Clone, Copy)]
pub struct VerifiedDeadline {
    pub deadline: Instant,
    pub fingerprint: [u8; 32],
}

#[derive(Clone, Copy)]
pub enum Observation {
    Verified(VerifiedDeadline),
    RetryAt(Instant),
    Closed,
}

impl Observation {
    pub fn due(self, now: Instant) -> bool {
        match self {
            Self::Verified(verified) => now >= verified.deadline,
            Self::RetryAt(deadline) => now >= deadline,
            Self::Closed => false,
        }
    }

    pub fn verified(self) -> Option<VerifiedDeadline> {
        match self {
            Self::Verified(verified) => Some(verified),
            _ => None,
        }
    }
}

/// 宿主对一次检查失败的分类：不可验签的记录关闭观察，其余错误稍后重试。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExpiryFailure {
    Closed,
    Retry,
}

struct PendingCheck<E> {
    turn_id: TurnId,
    version: i64,
    task: JoinHandle<Result<Option<VerifiedDeadline>, E>>,
}

pub struct ApprovalExpiry<E> {
    observed: HashMap<TurnId, (i64, Observation)>,
    pending: Option<PendingCheck<E>>,
}

impl<E> Default for ApprovalExpiry<E> {
    fn default() -> Self {
        Self {
            observed: HashMap::new(),
            pending: None,
        }
    }
}

impl<E: Send + 'static> ApprovalExpiry<E> {
    pub fn new() -> Self {
        Self::default()
    }

    /// 按活动 Turn 的顺序选择第一个到期或尚未观察的等待审批检查点。
    pub fn schedule(
        &mut self,
        waiting: &[(TurnId, i64)],
        now: Instant,
        spawn: impl FnOnce(
            TurnId,
            i64,
            Option<VerifiedDeadline>,
        ) -> JoinHandle<Result<Option<VerifiedDeadline>, E>>,
    ) {
        if self.pending.is_some() {
            return;
        }
        let current: HashMap<&TurnId, i64> = waiting
            .iter()
            .map(|(turn_id, version)| (turn_id, *version))
            .collect();
        self.observed
            .retain(|turn_id, (version, _)| current.get(turn_id) == Some(version));
        let Some((turn_id, version)) = waiting.iter().find(|(turn_id, _)| {
            self.observed
                .get(turn_id)
                .is_none_or(|(_, observation)| observation.due(now))
        }) else {
            return;
        };
        let verified = self
            .observed
            .get(turn_id)
            .and_then(|(_, observation)| observation.verified());
        let turn_id = turn_id.clone();
        self.pending = Some(PendingCheck {
            turn_id: turn_id.clone(),
            version: *version,
            task: spawn(turn_id, *version, verified),
        });
    }

    pub async fn complete(&mut self, classify: impl FnOnce(&E, &TurnId) -> ExpiryFailure) {
        let Some(check) = self.pending.as_mut() else {
            return std::future::pending().await;
        };
        let result = (&mut check.task).await;
        let check = self.pending.take().expect("pending approval check");
        let observation = match result {
            Ok(Ok(Some(verified))) => Observation::Verified(verified),
            Ok(Ok(None)) => Observation::Closed,
            Ok(Err(error)) => match classify(&error, &check.turn_id) {
                ExpiryFailure::Closed => Observation::Closed,
                ExpiryFailure::Retry => Observation::RetryAt(Instant::now() + STORAGE_RETRY_DELAY),
            },
            Err(_) => Observation::RetryAt(Instant::now() + STORAGE_RETRY_DELAY),
        };
        self.observed
            .insert(check.turn_id, (check.version, observation));
    }

    pub async fn drain(&mut self, classify: impl FnOnce(&E, &TurnId) -> ExpiryFailure) {
        if self.pending.is_some() {
            self.complete(classify).await;
        }
    }

    pub fn is_pending(&self) -> bool {
        self.pending.is_some()
    }
}

/// Decide whether to keep observing the checkpoint or suspend its waiting Turn.
/// The host verifies the seal and atomically compares the same record when suspending.
pub fn observe_checkpoint<E>(
    read: impl FnOnce() -> Result<Option<StoredApprovalCheckpoint>, E>,
    verified: Option<VerifiedDeadline>,
    verify: impl FnOnce(&StoredApprovalCheckpoint) -> Result<Option<Instant>, E>,
    suspend: impl FnOnce(&StoredApprovalCheckpoint) -> Result<(), E>,
) -> Result<Option<VerifiedDeadline>, E> {
    let Some(record) = read()? else {
        return Ok(None);
    };
    let fingerprint = checkpoint_fingerprint(&record);
    if !verified.is_some_and(|previous| {
        previous.fingerprint == fingerprint && Instant::now() >= previous.deadline
    }) && let Some(deadline) = verify(&record)?
    {
        return Ok(Some(VerifiedDeadline {
            deadline,
            fingerprint,
        }));
    }
    suspend(&record)?;
    Ok(None)
}

/// 把检查点身份与密封正文纳入同一指纹，避免误判未变化的记录。
pub fn checkpoint_fingerprint(record: &StoredApprovalCheckpoint) -> [u8; 32] {
    let mut hash = Sha256::new();
    for part in [
        &record.checkpoint_id,
        &record.turn_id,
        &record.session_id,
        &record.workspace_id,
        &record.owner_id,
        &record.sealed_json,
    ] {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part);
    }
    hash.update(record.waiting_version.to_be_bytes());
    hash.finalize().into()
}
