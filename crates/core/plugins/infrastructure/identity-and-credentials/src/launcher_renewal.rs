use crate::MAX_TOKEN_TTL;
use std::{io, sync::Arc, time::Duration};
use tokio::sync::watch;

pub const LAUNCHER_RENEWAL_INTERVAL: Duration =
    MAX_TOKEN_TTL.saturating_sub(Duration::from_secs(180));
const LAUNCHER_RETRY_INTERVAL: Duration = Duration::from_secs(30);

/// Renew through a blocking publication port and wait for any in-flight publication on stop.
pub async fn refresh_launcher_credential(
    mut stop: watch::Receiver<bool>,
    publish: Arc<dyn Fn() -> io::Result<()> + Send + Sync>,
    mut delay: Duration,
) {
    loop {
        tokio::select! {
            biased;
            _ = stop.wait_for(|stopped| *stopped) => return,
            () = tokio::time::sleep(delay) => {}
        }
        let publish = publish.clone();
        let issued = tokio::task::spawn_blocking(move || publish()).await;
        delay = if matches!(issued, Ok(Ok(()))) {
            LAUNCHER_RENEWAL_INTERVAL
        } else {
            agent_telemetry::event!(Warn, "could not renew local launcher credential");
            tracing::warn!(target: "codeagent_observability", "could not renew local launcher credential");
            LAUNCHER_RETRY_INTERVAL
        };
    }
}
