use super::*;
use updates_and_operations_contracts::updates::ReleasePackage;

fn package() -> ReleasePackage {
    ReleasePackage {
        version: "4.0.0".into(),
        package_type: "fixture".into(),
        download_url: "https://example.invalid/native.zip".into(),
        signature_url: None,
        package_name: "native.zip".into(),
        tag: None,
        create_time: None,
        commit_id: Some("c".repeat(40)),
        build_time: None,
        sha256: Some("a".repeat(64)),
        gray_group: None,
        release_notes: None,
    }
}

async fn online(temporary: &tempfile::TempDir) -> OnlineUpdates {
    let root = temporary.path().join("CodeAgent");
    std::fs::create_dir_all(&root).unwrap();
    OnlineUpdates::new(&OnlineUpdateConfig {
        root: root.to_path_buf(),
        public_key: ed25519_dalek::SigningKey::from_bytes(&[7; 32])
            .verifying_key()
            .to_bytes(),
        updater: None,
        launcher_managed: false,
        initial_delay: Duration::ZERO,
        interval: None,
    })
    .unwrap()
}

/// 登记一次已经结束的准备：磁盘上留下该代次，锁的弱引用已失效。
async fn finished_preparation(online: &OnlineUpdates, forced: bool) -> u64 {
    let generation = online.install.begin_online_prepare().unwrap();
    let mut authority = online.authority.lock().await;
    authority.profile_revision = Some(7);
    if forced {
        authority.last_forced = Some(package());
        authority.forced = Some(package());
    }
    authority.active = Some(ActivePreparation {
        operation: Weak::new(),
        selected: package(),
        profile_revision: 7,
        forced,
        generation,
        superseded: watch::channel(false).0,
    });
    generation
}

fn assert_withdrawn(online: &OnlineUpdates, generation: u64) {
    let status = online.status().unwrap();
    assert_eq!(status.state, Phase::Idle);
    assert!(status.generation > generation, "{status:?}");
}

#[tokio::test]
async fn retiring_a_profile_reuses_the_operation_lock_held_by_the_prepare_entry() {
    let temporary = tempfile::tempdir().unwrap();
    let online = online(&temporary).await;
    let generation = finished_preparation(&online, false).await;

    // 准备入口已经持有操作锁；重新加锁会冲突。
    let held = online.admit().unwrap();
    assert!(online.admit().is_err());
    online.retire_profile(7, Some(&held)).await.unwrap();
    assert_withdrawn(&online, generation);

    let authority = online.authority.lock().await;
    assert!(authority.active.is_none());
    assert_eq!(authority.profile_revision, None);
}

#[tokio::test]
async fn revoking_a_forced_stage_reuses_the_operation_lock_held_by_the_scheduler() {
    let temporary = tempfile::tempdir().unwrap();
    let online = online(&temporary).await;
    let generation = finished_preparation(&online, true).await;

    // 调度器为本轮查新持有操作锁；明确撤回强更时必须复用它。
    let held = online.admit().unwrap();
    online.observe_force(None, true, Some(&held)).await.unwrap();
    assert_withdrawn(&online, generation);

    let authority = online.authority.lock().await;
    assert!(authority.active.is_none());
    assert!(authority.forced.is_none());
    assert_eq!(authority.withdrawn, Some(package()));
}
