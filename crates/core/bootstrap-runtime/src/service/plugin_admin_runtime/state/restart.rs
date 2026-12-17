//! 无状态受管 Worker 的一次同签名包恢复，不参与 Turn 或调用账本。

use super::*;

pub(super) enum RestartState {
    Available,
    Waiting {
        pin: PluginPackagePin,
        since: Instant,
    },
    Consumed,
}

impl RestartState {
    pub(super) fn waiting(pin: PluginPackagePin) -> Self {
        Self::Waiting {
            pin,
            since: Instant::now(),
        }
    }

    pub(super) fn pending_pin(&self) -> Option<&PluginPackagePin> {
        match self {
            Self::Waiting { pin, .. } => Some(pin),
            _ => None,
        }
    }
}

impl RunningSelection {
    pub(super) async fn can_schedule_restart(
        &self,
        pin: &PluginPackagePin,
        gate: &WorkerRecoveryGate,
    ) -> bool {
        !self.blocked
            && !gate.closed()
            && matches!(self.restart, RestartState::Available)
            && self
                .launcher
                .is_restartable(self.binding.plugin_id(), pin)
                .await
            && !gate.closed()
    }

    pub(super) async fn restart_if_due(&mut self, gate: &WorkerRecoveryGate) {
        let RestartState::Waiting { pin, since } = &self.restart else {
            return;
        };
        if gate.closed() || self.blocked {
            self.restart = RestartState::Consumed;
            return;
        }
        if since.elapsed() < self.launcher.restart_cooldown() {
            return;
        }
        let pin = pin.clone();
        // 消费机会后再启动，后续即使新进程也退出也不会进入重启循环。
        self.restart = RestartState::Consumed;
        if let Err(error) = self.restart_exact(pin, gate).await {
            tracing::warn!(kind = ?error.kind(), "isolated Worker restart failed");
            if !gate.closed() {
                self.withdraw_failed_selection(gate).await;
            }
        }
    }

    async fn restart_exact(
        &mut self,
        pin: PluginPackagePin,
        gate: &WorkerRecoveryGate,
    ) -> io::Result<()> {
        if !self.selection_matches_disk(&pin).await? || gate.closed() {
            return Ok(());
        }
        // 冷却期间其他插件可以完成切换，实际启动前重新核对联合装配和签名包。
        let reservation = self
            .launcher
            .register_startup(self.binding.plugin_id(), &pin)
            .await?;
        if gate.closed() {
            return Ok(());
        }
        // 已进入阻塞启动的任务必须收束。不能丢弃 future 让候选脱离监督。
        let (mut router, worker, name) = self
            .launcher
            .launch_guarded(
                self.launcher.new_router()?,
                self.binding.with_pin(&pin),
                None,
                Some(gate.clone()),
            )
            .await?;
        if gate.closed() {
            stop_worker(worker).await;
            return Ok(());
        }
        let candidate =
            Instance::new(pin, worker, &self.binding, name, None, &self.launcher).await?;
        let verified = self.selection_matches_disk(&candidate.pin).await;
        if !matches!(verified, Ok(true)) {
            stop_worker(candidate.worker).await;
            return verified.map(|_| ());
        }
        let mut candidate = Some(candidate);
        let publication = gate
            .permit()
            .filter(|_| self.launcher.manager_available())
            .map(|_permit| {
                candidate
                    .as_ref()
                    .expect("candidate is pending")
                    .worker
                    .candidate()
                    .promote(&mut router)
                    .map_err(io::Error::other)?;
                // 精确选版没有发生切换，持久修订、确认回执和 Turn 都保持原有状态。
                self.router = router;
                self.active = candidate.take();
                self.unavailable_fault = None;
                self.publish_routes();
                reservation.keep();
                Ok(())
            });
        if let Some(candidate) = candidate {
            stop_worker(candidate.worker).await;
        }
        publication.unwrap_or(Ok(()))
    }

    async fn selection_matches_disk(&self, pin: &PluginPackagePin) -> io::Result<bool> {
        let inventory = self.launcher.inventory.clone();
        let id = self.binding.plugin_id().to_owned();
        let expected = self.durable.clone();
        let selected = expected
            .as_ref()
            .map_or_else(|| Some(self.binding.pin()), |record| record.active.clone());
        if selected.as_ref() != Some(pin) {
            return Ok(false);
        }
        let pin = pin.clone();
        tokio::task::spawn_blocking(move || {
            inventory
                .with_verified_activation(&id, |observed| {
                    if observed != expected.as_ref() {
                        return Ok(false);
                    }
                    inventory.load_pinned(&id, &pin).map_err(io::Error::other)?;
                    Ok(true)
                })
                .map_err(io::Error::other)?
        })
        .await
        .map_err(io::Error::other)?
    }

    pub(super) async fn withdraw_failed_selection(&mut self, gate: &WorkerRecoveryGate) {
        // 发布停用时保留精确的已选版本作为运维线索，不允许再次自动装载。
        if !self.blocked
            && (self.publish_recovery(None, gate, || true).await.is_ok() || gate.closed())
        {
            self.retire_selected().await;
            if let Ok(router) = self.launcher.new_router() {
                self.router = router;
            }
        } else {
            let _ = self.stop().await;
        }
    }
}
