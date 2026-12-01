//! 监督退出、备用进程过期及活动 Turn 排空。

use super::*;
use codeagent_plugin_extension_management::{RuntimeBreakerState, RuntimeHealthState};

impl RunningSelection {
    pub(in crate::service::plugin_admin_runtime) async fn maintain(
        &mut self,
        gate: &WorkerRecoveryGate,
    ) {
        // 正在持久化回执时，待切换实例持有业务写入锁，由结算路径统一撤下失联进程。
        if self.pending_migration.is_some() || !self.launcher.manager_available() {
            return;
        }
        self.restart_if_due(gate).await;
        if let Some(active) = &self.active
            && !active.worker.is_ready()
        {
            if gate.closed() || self.stateful {
                // 撤下失联实例并保留账本需要的最后持久版本号。
                self.retire_selected().await;
                return;
            }
            let failed = active.pin.clone();
            let fallback = self
                .previous
                .as_ref()
                .filter(|(instance, expires)| rollback_eligible(instance, *expires)())
                .map(|(instance, _)| instance);
            let mut router = self.router.clone();
            let result = active.worker.candidate().recover_disconnected(
                &mut router,
                fallback.map(|instance| instance.worker.candidate()),
            );
            if matches!(result, Ok(WorkerRecovery::RolledBack(_))) {
                let (fallback, expires) = self
                    .previous
                    .as_ref()
                    .expect("rollback retained a ready instance");
                let pin = fallback.pin.clone();
                let ready = rollback_eligible(fallback, *expires);
                if self.publish_recovery(Some(&pin), gate, ready).await.is_ok() {
                    self.restart = restart::RestartState::Available;
                    let retired = gate.permit().and_then(|_permit| {
                        let (previous, expires) = self.previous.as_ref()?;
                        if !rollback_eligible(previous, *expires)()
                            || !self.launcher.manager_available()
                        {
                            return None;
                        }
                        self.router = router;
                        let (restored, _) =
                            self.previous.take().expect("verified previous instance");
                        let retired = self.active.replace(restored);
                        self.publish_routes();
                        retired
                    });
                    if let Some(retired) = retired {
                        self.retire(retired, Instant::now()).await;
                    } else {
                        // 持久提交后若边界关闭或实例又掉线，只保留刚提交的选版证据。
                        self.retire_selected().await;
                    }
                    return;
                }
            }
            if self.can_schedule_restart(&failed, gate).await {
                self.restart = restart::RestartState::waiting(failed);
                self.retire_selected().await;
                if let Ok(router) = self.launcher.new_router() {
                    self.router = router;
                }
            } else if gate.closed() && !self.blocked {
                self.retire_selected().await;
            } else {
                self.withdraw_failed_selection(gate).await;
            }
            return;
        }
        if self.previous.as_ref().is_some_and(|(instance, expires)| {
            *expires <= Instant::now() || !instance.worker.is_ready()
        }) && let Some((instance, expires)) = self.previous.take()
        {
            self.publish_routes();
            self.retire(instance, expires).await;
        }
        for (instance, expires) in std::mem::take(&mut self.draining) {
            self.retire(instance, expires).await;
        }
    }

    pub(super) async fn retire(&mut self, instance: Instance, expires: Instant) {
        if expires > Instant::now()
            && instance
                .capability
                .as_ref()
                .is_some_and(|tool| tool.has_leases())
            && instance.worker.is_ready()
        {
            self.draining.push((instance, expires));
            return;
        }
        stop_worker(instance.worker).await;
        let _ = self
            .router
            .complete_drain(self.binding.plugin_id(), &instance.pin.version);
    }

    pub(super) async fn retire_selected(&mut self) {
        self.retain_active_fault();
        let active = self.active.take();
        let previous = self.previous.take();
        self.publish_routes();
        if self.stateful {
            *self.state_gate.freeze().await = None;
        }
        if let Some(active) = active {
            self.retire(active, Instant::now() + ROLLBACK_WINDOW).await;
        }
        if let Some((previous, expires)) = previous {
            self.retire(previous, expires).await;
        }
    }

    pub(in crate::service::plugin_admin_runtime) async fn stop(&mut self) -> io::Result<()> {
        self.blocked = true;
        self.restart = restart::RestartState::Consumed;
        self.retain_active_fault();
        let active = self.active.take();
        let previous = self.previous.take();
        self.publish_routes();
        let pending = self.pending_migration.take();
        let state_gate = self.stateful.then(|| self.state_gate.clone());
        let seal = async move {
            match pending {
                Some(mut pending) => {
                    *pending.state_write = None;
                    pending.stop().await
                }
                None => {
                    if let Some(gate) = state_gate {
                        *gate.freeze().await = None;
                    }
                    Ok(())
                }
            }
        };
        // 停止进程可唤醒等待 IPC 的调用，同时仍等待已进入 SQLite 的提交结束。
        let (active, previous, pending) = tokio::join!(
            stop(active),
            stop(previous.map(|(instance, _)| instance)),
            seal,
        );
        let mut result = active.and(previous).and(pending);
        for (instance, _) in std::mem::take(&mut self.draining) {
            let stopped = stop(Some(instance)).await;
            result = result.and(stopped);
        }
        result
    }

    fn retain_active_fault(&mut self) {
        if let Some(active) = &self.active {
            // 仅允许同一持久签名选版读到已退场实例的故障。
            self.unavailable_fault = active
                .worker
                .host_observation()
                .fault_observation()
                .latest()
                .map(|fault| (active.pin.clone(), fault));
        }
    }
}

fn rollback_eligible(
    instance: &Instance,
    expires: Instant,
) -> impl Fn() -> bool + Send + 'static + use<> {
    let is_ready = instance.worker.readiness_check();
    let outbound = instance.worker.remote();
    let exposes_business = instance.capability.is_some();
    move || {
        expires > Instant::now()
            && is_ready()
            && (!exposes_business
                || outbound
                    .as_ref()
                    .and_then(|remote| remote.health_report())
                    .is_some_and(|health| {
                        health.breaker == RuntimeBreakerState::Closed
                            && health.state != RuntimeHealthState::Unhealthy
                    }))
    }
}

async fn stop(instance: Option<Instance>) -> io::Result<()> {
    match instance {
        Some(instance) => instance.worker.stop().await,
        None => Ok(()),
    }
}
