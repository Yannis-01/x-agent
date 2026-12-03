use configuration_and_feature_flags_contracts::services::feature_flags::{
    FeatureFlagProvider, RefreshOutcome,
};
use cordis_plugin_sdk::GenerationCancellation;
use std::{sync::Arc, time::Duration};
use tokio::{sync::watch, time::sleep};

pub(crate) async fn run(
    provider: Arc<dyn FeatureFlagProvider>,
    interval: Option<Duration>,
    revision: watch::Sender<u64>,
    cancellation: GenerationCancellation,
) {
    let interval = interval
        .filter(|interval| !interval.is_zero())
        .map(|interval| interval.mul_f64(0.9 + rand::random::<f64>() * 0.2));
    let can_publish = || !cancellation.is_cancelled();
    loop {
        if provider.refresh(&can_publish).await == RefreshOutcome::Updated && can_publish() {
            revision.send_modify(|value| *value = value.saturating_add(1));
        }
        let Some(interval) = interval else {
            // Keep the subscription live for the plugin generation after the only refresh.
            cancellation.cancelled().await;
            return;
        };
        sleep(interval).await;
    }
}
