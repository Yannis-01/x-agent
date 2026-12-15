//! 已决审批的扫描任务与按等待版本缓存的终态。
//!
//! 扫描任务和版本匹配由本插件持有；具体存储读取由宿主注入，插件不依赖组合根状态。

use authorization_and_approval_contracts::{
    LinkedApprovalState, ReadyApproval, RuntimeApprovalStoreError,
};
use core_contracts::TurnId;
use std::collections::HashMap;
use tokio::task::{JoinHandle, spawn_blocking};

#[derive(Default)]
pub struct ReadyApprovals {
    task: Option<JoinHandle<Result<Vec<ReadyApproval>, RuntimeApprovalStoreError>>>,
    resolved: HashMap<TurnId, (i64, LinkedApprovalState)>,
}

impl ReadyApprovals {
    pub fn new() -> Self {
        Self::default()
    }

    /// 存在等待审批的 Turn 且没有在途扫描时发起一次读取。
    pub fn scan(
        &mut self,
        waiting: bool,
        read: impl FnOnce() -> Result<Vec<ReadyApproval>, RuntimeApprovalStoreError> + Send + 'static,
    ) {
        if self.task.is_none() && waiting {
            self.task = Some(spawn_blocking(read));
        }
    }

    pub async fn complete(&mut self) {
        let Some(task) = &mut self.task else {
            return std::future::pending().await;
        };
        self.resolved = match task.await {
            Ok(Ok(ready)) => ready
                .into_iter()
                .map(|entry| {
                    (
                        TurnId::from(entry.turn_id.as_str()),
                        (entry.waiting_version, entry.state),
                    )
                })
                .collect(),
            // A failed read cannot authorize dispatch from an earlier scan.
            _ => HashMap::new(),
        };
        self.task = None;
    }

    pub fn disposition(
        &self,
        turn_id: &TurnId,
        waiting_version: i64,
    ) -> Option<LinkedApprovalState> {
        self.resolved
            .get(turn_id)
            .filter(|(version, _)| *version == waiting_version)
            .map(|(_, state)| *state)
    }

    pub async fn drain(&mut self) {
        if self.task.is_some() {
            self.complete().await;
        }
    }

    pub fn is_pending(&self) -> bool {
        self.task.is_some()
    }
}
