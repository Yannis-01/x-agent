//! 在同一已认证连接上应用持久健康配置并唤醒冷却器。

use super::*;
use codeagent_plugin_configuration_and_feature_flags::{
    ConfigSnapshot, Profile, PublishedProfile, SCHEMA_VERSION,
};
use codeagent_plugin_extension_management::RuntimeHealthState;

fn profile(revision: u64, error_rate: u8, cooldown: u64) -> Arc<ConfigSnapshot> {
    let mut profile = Profile::default();
    profile.runtime.plugin_health.error_rate_percent = error_rate;
    profile.runtime.plugin_health.cooldown_seconds = cooldown;
    Arc::new(ConfigSnapshot {
        revision,
        schema_version: SCHEMA_VERSION,
        created_at: SystemTime::now(),
        profile,
        sources: Vec::new(),
    })
}

#[tokio::test]
async fn hot_policy_wakes_the_existing_supervisor_without_a_handshake_or_losing_history() {
    let initial = profile(1, 100, 3_600);
    let published = PublishedProfile::new(initial.clone());
    let activity = Arc::new(Activity::default());
    let (caller, callee) = tokio::io::duplex(32 * 1024);
    let service = WorkerServer::new(Peer(activity.clone()));
    let served = tokio::spawn(async move {
        Server::builder()
            .add_service(service)
            .serve_with_incoming(
                stream::iter([Ok::<_, io::Error>(callee)]).chain(stream::pending()),
            )
            .await
            .unwrap();
    });
    let remote = ReadOnlyRemote::connect_monitored(
        LocalWorkerIo::in_process(caller),
        &config(),
        Duration::from_secs(2),
        RemoteHealthConfig::from_published_profile(&initial, None),
        false,
    )
    .await
    .unwrap();
    let supervisor = tokio::spawn({
        let remote = remote.clone();
        let published = published.clone();
        async move {
            tokio::select! {
                () = remote.supervise_health() => panic!("unexpected disconnect"),
                () = remote.follow_health_profile(Some(published.into()), None) => panic!("profile observation ended"),
            }
        }
    });

    assert_eq!(
        remote
            .invoke_stream(
                request("old-policy", b"fault"),
                Instant::now() + Duration::from_secs(2),
                pending()
            )
            .await,
        Err(RemoteError::Unavailable)
    );
    assert_eq!(
        remote.health_report().unwrap().state,
        RuntimeHealthState::Healthy
    );
    assert_eq!(remote.health_report().unwrap().samples, 1);

    published.publish(profile(2, 5, 3_600));
    wait_for(&remote, RuntimeHealthState::Unhealthy).await;
    assert_eq!(remote.health_report().unwrap().samples, 1);
    assert_eq!(activity.health_calls.load(Ordering::Acquire), 1);

    published.publish(profile(3, 100, 1));
    wait_for(&remote, RuntimeHealthState::Healthy).await;
    assert_eq!(remote.health_report().unwrap().samples, 1);
    assert_eq!(activity.health_calls.load(Ordering::Acquire), 4);
    assert_eq!(activity.streaming_calls.load(Ordering::Acquire), 1);
    supervisor.abort();
    served.abort();
}

async fn wait_for(remote: &ReadOnlyRemote, expected: RuntimeHealthState) {
    timeout(Duration::from_secs(4), async {
        loop {
            if remote.health_report().unwrap().state == expected {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}
