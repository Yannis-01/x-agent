//! 审批续跑命令、调度器交接队列与候选筛选。
//!
//! 命令 DTO、幂等键校验、队列与候选筛选顺序由本插件持有。队列的发现密钥和调度器
//! 错误类型保持泛型，宿主无需向插件暴露自己的检查点密钥或调度错误。

use super::decision::is_runtime_approval_id;
use authorization_and_approval_contracts::{
    ApprovalRenewalCommand, ApprovalRenewalPage, ApprovalRenewalReceipt, RuntimeApprovalStore,
    RuntimeApprovalStoreError, StoredApprovalCheckpoint,
};
use serde::Deserialize;
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, oneshot};

#[cfg(test)]
#[path = "../../../tests/unit/plugin/approval/renewal.rs"]
mod tests;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RenewalInput {
    pub request_id: String,
    pub idempotency_key: String,
    pub turn_state_version: i64,
}

pub struct Renewal {
    pub previous_approval_id: String,
    pub input: RenewalInput,
}

impl Renewal {
    pub fn as_record(&self) -> ApprovalRenewalCommand<'_> {
        ApprovalRenewalCommand {
            previous_approval_id: &self.previous_approval_id,
            request_id: &self.input.request_id,
            idempotency_key: &self.input.idempotency_key,
            suspended_version: self.input.turn_state_version,
        }
    }
}

pub fn valid_request_key(value: &str) -> bool {
    !value.is_empty() && value.len() <= 128 && value.bytes().all(|byte| byte.is_ascii_graphic())
}

pub struct QueuedRenewal<E> {
    pub command: Renewal,
    pub reply: oneshot::Sender<Result<ApprovalRenewalReceipt, E>>,
}

struct RenewalWorker<K, E> {
    sender: mpsc::Sender<QueuedRenewal<E>>,
    checkpoint_key: K,
}

/// 续跑命令队列；同一时刻只把命令交给持有当前检查点密钥的调度器。
pub struct RenewalQueue<K, E> {
    worker: Arc<Mutex<Option<RenewalWorker<K, E>>>>,
}

impl<K, E> Clone for RenewalQueue<K, E> {
    fn clone(&self) -> Self {
        Self {
            worker: self.worker.clone(),
        }
    }
}

impl<K, E> Default for RenewalQueue<K, E> {
    fn default() -> Self {
        Self {
            worker: Arc::new(Mutex::new(None)),
        }
    }
}

impl<K: Clone + Send + 'static, E: Send + 'static> RenewalQueue<K, E> {
    /// 只交给持有当前 Provider 和门禁的调度器，未配置执行能力时明确拒绝。
    pub fn attach(&self, key: &K) -> Option<mpsc::Receiver<QueuedRenewal<E>>> {
        let mut current = self.worker.lock().ok()?;
        if current
            .as_ref()
            .is_some_and(|worker| !worker.sender.is_closed())
        {
            return None;
        }
        let (sender, receive) = mpsc::channel(8);
        *current = Some(RenewalWorker {
            sender,
            checkpoint_key: key.clone(),
        });
        Some(receive)
    }

    pub fn discovery_key(&self) -> Option<K> {
        self.worker
            .lock()
            .ok()?
            .as_ref()
            .filter(|worker| !worker.sender.is_closed())
            .map(|worker| worker.checkpoint_key.clone())
    }

    pub async fn submit(
        &self,
        command: Renewal,
    ) -> Result<ApprovalRenewalReceipt, RenewalSubmitError<E>> {
        let (reply, response) = oneshot::channel();
        let sender = self
            .worker
            .lock()
            .map_err(|_| RenewalSubmitError::Unavailable)?
            .as_ref()
            .map(|worker| worker.sender.clone())
            .ok_or(RenewalSubmitError::Unavailable)?;
        sender
            .try_send(QueuedRenewal { command, reply })
            .map_err(|_| RenewalSubmitError::Unavailable)?;
        response
            .await
            // 调度器已经取走命令时，通道断开不能证明续期未写入。
            .map_err(|_| RenewalSubmitError::OutcomeUnknown)?
            .map_err(RenewalSubmitError::Worker)
    }
}

pub enum RenewalSubmitError<E> {
    Unavailable,
    OutcomeUnknown,
    Worker(E),
}

/// 先按运行时审批标识过滤，再调用宿主提供的密封检查点验签。
pub fn renewal_candidates(
    store: &dyn RuntimeApprovalStore,
    after: Option<&str>,
    verify: &mut dyn FnMut(&str, &StoredApprovalCheckpoint) -> bool,
) -> Result<ApprovalRenewalPage, RuntimeApprovalStoreError> {
    store.renewal_candidates(after, &mut |id, checkpoint| {
        is_runtime_approval_id(id) && verify(id, checkpoint)
    })
}
