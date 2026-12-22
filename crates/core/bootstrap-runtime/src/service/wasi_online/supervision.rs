//! 跟随已发布健康配置，冷却后为仍持有的精确包调度合成探测。

use super::{WasiOnline, WasiSnapshot};
use crate::wasi_tool::invocation::WasiProbeOutcome;
use codeagent_plugin_configuration_and_feature_flags::{PluginHealth, PublishedProfile};
use codeagent_plugin_extension_management::RuntimeHealthPolicy;
use codeagent_plugin_sandbox_isolation::wasm_host::{WasiHealthError, WasiHealthSample};
use std::{sync::Arc, time::Duration};
use tokio::{
    sync::watch,
    time::{Instant, MissedTickBehavior},
};

const HEALTH_TICK: Duration = Duration::from_millis(250);

pub(super) fn policy(health: &PluginHealth) -> RuntimeHealthPolicy {
    RuntimeHealthPolicy {
        window: Duration::from_secs(health.window_seconds),
        error_rate_percent: health.error_rate_percent,
        p95_baseline_multiplier: health.p95_baseline_multiplier,
        cooldown: Duration::from_secs(health.cooldown_seconds),
        ..RuntimeHealthPolicy::default()
    }
}

impl WasiOnline {
    /// 按已发布 Profile 监督当前及仍可精确恢复的旧包。读状态接口不会触发探测。
    pub(crate) async fn supervise_health(
        self,
        mut stop: watch::Receiver<bool>,
        profiles: Option<PublishedProfile>,
    ) {
        let mut interval = tokio::time::interval(HEALTH_TICK);
        interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut revision = None;
        while !*stop.borrow() {
            tokio::select! {
                biased;
                _ = stop.wait_for(|stopped| *stopped) => break,
                _ = interval.tick() => {}
            }
            if let Some(profile) = profiles.as_ref().map(PublishedProfile::current)
                && revision != Some(profile.revision)
            {
                revision = Some(profile.revision);
                if let Err(error) = self.host.configure_wasi_health(
                    policy(&profile.profile.runtime.plugin_health),
                    Instant::now().into_std(),
                ) {
                    let error_type = match error {
                        WasiHealthError::InvalidPolicy(_) => "invalid_policy",
                        WasiHealthError::Unavailable => "unavailable",
                    };
                    tracing::warn!(
                        { "error.type" = error_type },
                        "WASI health profile could not be applied"
                    );
                }
            }
            let targets = self.health_targets();
            // 并行探测已选择的少量包。收束时等待本轮已开始的有界探测结束。
            futures_util::future::join_all(targets.iter().map(|target| async {
                target.recover_health().await;
            }))
            .await;
        }
    }

    fn health_targets(&self) -> Vec<Arc<WasiSnapshot>> {
        self.manager
            .select_route(|| self.read_health_targets())
            .unwrap_or_default()
    }

    fn read_health_targets(&self) -> Vec<Arc<WasiSnapshot>> {
        let Ok(routes) = self.routes.lock() else {
            return Vec::new();
        };
        let now = std::time::Instant::now();
        routes
            .values()
            .flat_map(|route| {
                route.active.iter().chain(
                    route
                        .previous
                        .iter()
                        .filter(|(_, expires)| *expires > now)
                        .map(|(snapshot, _)| snapshot),
                )
            })
            .cloned()
            .collect()
    }
}

impl WasiSnapshot {
    fn probe_policy_active(&self) -> bool {
        self.tools.policy_active()
    }

    pub(super) async fn recover_health(&self) -> WasiProbeOutcome {
        if self.is_stopped() || self.exhausted_resource().is_some() || !self.probe_policy_active() {
            return WasiProbeOutcome::Deferred;
        }
        let Some(sample) = self
            .package_health()
            .and_then(|health| health.admit_probe(Instant::now().into_std()))
        else {
            return WasiProbeOutcome::Deferred;
        };
        let outcome = self.probe().await;
        // 真实资源封存与紧急撤销优先于健康窗口，迟到探测不恢复该包。
        if self.is_stopped() || self.exhausted_resource().is_some() {
            return WasiProbeOutcome::Deferred;
        }
        complete_probe(
            sample,
            outcome,
            Instant::now().into_std(),
            self.probe_policy_active(),
        )
    }
}

fn complete_probe(
    sample: WasiHealthSample<'_>,
    outcome: WasiProbeOutcome,
    end: std::time::Instant,
    policy_active: bool,
) -> WasiProbeOutcome {
    // 等待阶段的最后一个复核点。旧代归还租约，既不恢复本包也不延长其冷却。
    if !policy_active {
        return WasiProbeOutcome::Deferred;
    }
    match outcome {
        WasiProbeOutcome::Healthy => sample.record(end, false),
        WasiProbeOutcome::GuestFailed => sample.record(end, true),
        // 未取得有效来宾结论时，仅归还本轮许可。监督器下一个周期可再探测。
        WasiProbeOutcome::Deferred => drop(sample),
    }
    outcome
}

#[cfg(test)]
#[path = "../../../tests/unit/service/wasi_online/supervision/tests.rs"]
mod tests;
