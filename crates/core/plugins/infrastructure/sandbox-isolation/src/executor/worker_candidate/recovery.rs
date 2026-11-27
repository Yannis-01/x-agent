//! 依据当前连接状态回滚或撤下动态路由。

use super::*;

#[derive(Debug, Eq, PartialEq)]
pub enum WorkerRecovery {
    RolledBack(PluginIdentity),
    Withdrawn,
}

impl WorkerCandidate {
    /// 管理停用与断连使用同一实例检查和排空转换。
    pub fn withdraw(&self, router: &mut dyn PluginRouting) -> Result<(), RouteError> {
        router.withdraw_running_attempt(&self.attempt)
    }

    /// 等待实例进入排空或终止。路由变更前仍以实时状态为准。
    pub async fn wait_for_disconnect(&self) -> WorkerReadiness {
        let mut observer = self.readiness.clone();
        observer
            .wait_for(|state| disconnected(*state))
            .await
            .map(|state| *state)
            .unwrap_or(WorkerReadiness::Closed)
    }

    /// 失联实例所在的路由尝试回滚到仍就绪的上一实例。不可回滚时撤下新调用入口。
    pub fn recover_disconnected(
        &self,
        router: &mut dyn PluginRouting,
        fallback: Option<&Self>,
    ) -> Result<WorkerRecovery, WorkerCandidateError> {
        match fallback {
            Some(previous) => self.recover_disconnected_group(router, &[(self, previous)]),
            None => self.recover_disconnected_group(router, &[]),
        }
    }

    /// 监督器提供切流涉及的当前实例与上一实例。只有全组旧实例仍就绪且通过依赖校验时才切回。
    pub fn recover_disconnected_group(
        &self,
        router: &mut dyn PluginRouting,
        routes: &[(&Self, &Self)],
    ) -> Result<WorkerRecovery, WorkerCandidateError> {
        let active = self.readiness.borrow();
        let state = self.observed_state(*active);
        if !disconnected(state) {
            return Err(WorkerCandidateError::StillConnected(state));
        }
        if let Some(previous) = self.try_group_rollback(router, routes) {
            return Ok(WorkerRecovery::RolledBack(previous));
        }
        router.withdraw_running_attempt(&self.attempt)?;
        Ok(WorkerRecovery::Withdrawn)
    }

    fn try_group_rollback(
        &self,
        router: &mut dyn PluginRouting,
        routes: &[(&Self, &Self)],
    ) -> Option<PluginIdentity> {
        let (_, restored) = routes
            .iter()
            .find(|(current, _)| std::ptr::eq(*current, self))?;
        let mut ids = BTreeSet::new();
        for (current, previous) in routes {
            let active = current.attempt.plugin();
            let standby = previous.attempt.plugin();
            if active.plugin_id != standby.plugin_id
                || active.version == standby.version
                || !ids.insert(&active.plugin_id)
            {
                return None;
            }
        }

        // 每个备用观察守卫保留至整组路由发布时，和失联实例的守卫使用同一同步边界。
        let mut observers = Vec::with_capacity(routes.len());
        for (_, previous) in routes {
            let standby = previous.readiness.borrow();
            if previous.observed_state(*standby) != WorkerReadiness::Ready {
                return None;
            }
            observers.push(standby);
        }
        let attempts: Vec<_> = routes
            .iter()
            .map(|(current, previous)| (&current.attempt, &previous.attempt))
            .collect();
        router.rollback_running_attempts(&attempts).ok()?;
        Some(restored.attempt.plugin().clone())
    }
}

fn disconnected(state: WorkerReadiness) -> bool {
    matches!(
        state,
        WorkerReadiness::HandshakeTimedOut
            | WorkerReadiness::ProbeFailed
            | WorkerReadiness::ProbeTimedOut
            | WorkerReadiness::Draining
            | WorkerReadiness::Closed
    )
}
