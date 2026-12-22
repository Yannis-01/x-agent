use super::{
    OfferMode, ReleaseQueryRuntime, SelectedOffer, forced_target_is_current, supports_silent,
};
use std::time::Duration;
use tokio::task::JoinHandle;
use updates_and_operations_contracts::updates::{UpdateError, UpdateKind};

impl ReleaseQueryRuntime {
    pub(crate) fn start_scheduler(&self) -> Option<JoinHandle<()>> {
        let (initial, interval) = self
            .online
            .as_ref()
            .map_or((Duration::ZERO, None), |online| {
                (online.initial_delay, online.interval)
            });
        if interval.is_none() && self.config.force_endpoint.is_none() {
            return None;
        }
        let runtime = self.clone();
        Some(tokio::spawn(async move {
            let mut start = tokio::time::Instant::now() + initial;
            let startup_offer = if runtime.config.force_endpoint.is_some() {
                runtime
                    .while_running(runtime.check_startup_force())
                    .await
                    .ok()
                    .flatten()
            } else {
                None
            };
            let Some(interval) = interval else { return };
            if let Some(offer) =
                startup_offer.filter(|selection| supports_silent(&selection.offer.package))
            {
                runtime.run_silent_attempt(Some(offer)).await;
                let now = tokio::time::Instant::now();
                if start <= now {
                    start = now + interval;
                }
            }
            let mut ticks = tokio::time::interval_at(start, interval);
            ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    biased;
                    () = runtime.stopped() => break,
                    _ = ticks.tick() => runtime.run_silent_attempt(None).await,
                }
            }
        }))
    }

    async fn run_silent_attempt(&self, startup_offer: Option<SelectedOffer>) {
        let Some(_permit) = self.activity.admit().filter(|_| !self.stopping()) else {
            return;
        };
        let Some(online) = &self.online else { return };
        let Ok(operation) = online.admit() else {
            return;
        };
        let suppressed = match online.install.silent_suppressed() {
            Ok(suppressed) => suppressed,
            Err(error) => {
                agent_telemetry::event!(Warn, "could not read silent update state");
                tracing::warn!(target: "codeagent_updates", kind = ?error.kind(), "could not read silent update state");
                return;
            }
        };
        if suppressed
            && !online
                .status()
                .is_ok_and(|state| state.staged_version().is_some())
        {
            return;
        }
        let offer = self
            .while_running(async {
                if let Some(offer) = startup_offer
                    && self.ensure_profile(&offer.profile).is_ok()
                {
                    return Ok(Some(offer));
                }
                let profile = self.profile_snapshot();
                let mut offers = self.offers_for(&profile, Some(&operation)).await?;
                offers.startup_rule = None;
                let force = self.read_force(&profile).await?;
                Ok(self
                    .query_offer(
                        Some(OfferMode::Silent),
                        Some(&operation),
                        &mut offers.selected,
                        force,
                        &profile,
                    )
                    .await?
                    .offer
                    .map(|offer| SelectedOffer { offer, profile }))
            })
            .await;
        let Ok(Some(SelectedOffer { offer, profile })) = offer else {
            return;
        };
        let mut package = offer.package;
        // 目标被强更替换时登记类型也随之变化，否则明确撤回时会跳过它。
        let mut forced = offer.kind == UpdateKind::Forced;
        while !suppressed && !self.stopping() && supports_silent(&package) {
            let result = self
                .prepare_with_fallback(online, &operation, &package, &profile, |_, _| {}, forced)
                .await;
            let mut offers = self.offers.lock().await;
            if self.ensure_profile(&profile).is_err() {
                return;
            }
            let result = match result {
                Ok(receipt) => online
                    .ensure_current(&operation, &package)
                    .await
                    .map(|_| receipt),
                Err(error) => Err(error),
            };
            let success = match result {
                Err(UpdateError::OfferChanged) => {
                    let Some(replacement) = online
                        .latest_forced()
                        .await
                        .filter(|replacement| !forced_target_is_current(replacement, &self.config))
                    else {
                        return;
                    };
                    if replacement == package {
                        return;
                    }
                    package = replacement;
                    forced = true;
                    continue;
                }
                Ok(receipt) if !receipt.activated => {
                    offers.selected = None;
                    true
                }
                Ok(_) | Err(UpdateError::Retired | UpdateError::StateConflict) => return,
                Err(error) => {
                    agent_telemetry::event!(Warn, "silent update failed");
                    tracing::warn!(target: "codeagent_updates", code = error.code(), "silent update failed");
                    false
                }
            };
            if let Err(error) = online.install.record_silent_result(success) {
                agent_telemetry::event!(Warn, "could not record silent update result");
                tracing::warn!(target: "codeagent_updates", kind = ?error.kind(), "could not record silent update result");
            }
            return;
        }
    }
}
