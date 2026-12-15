use codeagent_plugin_runtime_diagnostics::{
    health::{CheckSource, CheckStatus},
    worker_probe::{ProbeOutcome, run, until_retired},
};
use std::{
    future::{pending, ready},
    time::Duration,
};
use tokio::sync::oneshot;

const BUDGET: Duration = Duration::from_secs(5);

#[tokio::test]
async fn worker_health_distinguishes_healthy_and_unavailable_dependency() {
    for (reply, expected) in [
        (ProbeOutcome::Healthy, CheckStatus::Healthy),
        (ProbeOutcome::Unavailable, CheckStatus::Unavailable),
    ] {
        let result = until_retired(
            pending(),
            run(BUDGET, || true, || Some(()), |_| ready(reply)),
        )
        .await;
        assert_eq!(result, (CheckSource::Probe, expected));
    }
}

#[tokio::test]
async fn retirement_drops_active_probe_and_prevents_new_probe() {
    let (entered, started) = oneshot::channel();
    let (retire, retired) = oneshot::channel();
    let (released, release) = oneshot::channel::<()>();
    let probe = tokio::spawn(until_retired(
        async {
            let _ = retired.await;
        },
        run(
            BUDGET,
            || true,
            || Some(released),
            |_| async {
                entered.send(()).unwrap();
                pending().await
            },
        ),
    ));
    started.await.unwrap();
    retire.send(()).unwrap();
    assert_eq!(
        probe.await.unwrap(),
        (CheckSource::Observation, CheckStatus::Unavailable)
    );
    assert!(release.await.is_err());

    let result = until_retired(ready(()), async { panic!("retired Worker was probed") }).await;
    assert_eq!(result, (CheckSource::Observation, CheckStatus::Unavailable));
}
