//! 使用真实管理器和撤销账本固定新探测与迟到结果的边界。

use super::*;
use crate::{
    InstalledPluginInventory, install_local_plugin, service::lock_data_dir, tests::wasi_component,
};
use codeagent_plugin_extension_management::{
    HostCompatibility, PluginManagerPlugin, PluginManagerService, PluginPackagePin, TrustedKeyRing,
};
use cordis_rs::sdk::PropertyContextExt as _;
use cordis_rs::{FiberHandle, PreparedPlugin, Runtime};
use ed25519_dalek::SigningKey;
use std::{path::Path, sync::Mutex};
use tokio::sync::oneshot;

const PLUGIN_ID: &str = "fixture.probe";
const BUDGET: Duration = Duration::from_secs(2);

async fn manager(runtime: &Runtime) -> (FiberHandle, Arc<PluginManagerService>) {
    let context = runtime.context();
    let fiber = context
        .spawn(PreparedPlugin::prepare(PluginManagerPlugin, HostCompatibility::default()).unwrap())
        .await
        .unwrap();
    // WorkerProbeFence owns Arc<PluginManagerService> across probes and retirement.
    (
        fiber,
        context
            .reflect()
            .get::<PluginManagerService>(cordis_rs::ServiceVisibility::Published)
            .unwrap()
            .unwrap(),
    )
}

fn pin(version: &str) -> PluginPackagePin {
    PluginPackagePin {
        version: version.into(),
        package_sha256: "a".repeat(64),
    }
}

fn install(data: &Path, trust: &TrustedKeyRing, version: &str) -> PluginPackagePin {
    let package = wasi_component::signed_configured_wasi_fixture(
        PLUGIN_ID,
        version,
        "tool",
        &["uppercase"],
        "verified",
        "allowlisted",
        ("", &[], ""),
    );
    let path = data.join(format!("signed-{version}.zip"));
    std::fs::write(&path, &package).unwrap();
    let installed = install_local_plugin(data, &path, trust).unwrap();
    PluginPackagePin {
        version: installed.receipt.version,
        package_sha256: installed.receipt.package_sha256,
    }
}

#[tokio::test]
async fn retired_manager_denies_probes_and_stale_replies_even_after_replacement() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (retiring, old_manager) = manager(&runtime).await;
    let data = tempfile::tempdir().unwrap();
    let inventory = InstalledPluginInventory::open(data.path(), TrustedKeyRing::default()).unwrap();
    let lease = Arc::new(lock_data_dir(data.path()).unwrap());
    let old = WorkerProbeFence::new(
        old_manager,
        inventory.dispatch_fence(PLUGIN_ID, pin("1.0.0")),
        lease.clone(),
    );
    let (started, entering) = oneshot::channel();
    let (release, finishing) = oneshot::channel();
    let admitted = old.clone();
    let probe = tokio::spawn(async move {
        admitted
            .run(
                BUDGET,
                || true,
                |_| async move {
                    started.send(()).unwrap();
                    finishing.await.unwrap();
                    Ok(WorkerProbeState::Healthy)
                },
            )
            .await
    });
    entering.await.unwrap();
    retiring.dispose().await.unwrap();
    let (replacement, fresh_manager) = manager(&runtime).await;
    release.send(()).unwrap();
    assert_eq!(
        probe.await.unwrap(),
        (CheckSource::Probe, CheckStatus::Unavailable)
    );
    assert_eq!(
        old.run(
            BUDGET,
            || true,
            |_| async { panic!("retired manager must deny the RPC") }
        )
        .await,
        (CheckSource::Observation, CheckStatus::Unavailable)
    );
    let fresh = WorkerProbeFence::new(
        fresh_manager,
        inventory.dispatch_fence(PLUGIN_ID, pin("1.0.0")),
        lease,
    );
    assert_eq!(
        fresh
            .run(BUDGET, || true, |_| async { Ok(WorkerProbeState::Healthy) })
            .await,
        (CheckSource::Probe, CheckStatus::Healthy)
    );
    replacement.dispose().await.unwrap();
}

#[tokio::test]
async fn exact_package_revocation_closes_only_its_probe_route() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (fiber, manager) = manager(&runtime).await;
    let data = tempfile::tempdir().unwrap();
    let mut trust = TrustedKeyRing::default();
    trust
        .insert(
            "fixture",
            SigningKey::from_bytes(&[0x23; 32])
                .verifying_key()
                .to_bytes(),
        )
        .unwrap();
    let revoked = install(data.path(), &trust, "1.0.0");
    let replacement = install(data.path(), &trust, "2.0.0");
    let inventory = InstalledPluginInventory::open(data.path(), trust).unwrap();
    let lease = Arc::new(lock_data_dir(data.path()).unwrap());
    let fence = WorkerProbeFence::new(
        manager.clone(),
        inventory.dispatch_fence(PLUGIN_ID, revoked.clone()),
        lease.clone(),
    );
    let (running, observed) = oneshot::channel();
    let (release, finishing) = oneshot::channel();
    let in_flight = fence.clone();
    let probe = tokio::spawn(async move {
        in_flight
            .run(
                BUDGET,
                || true,
                |_| async move {
                    running.send(()).unwrap();
                    finishing.await.unwrap();
                    Ok(WorkerProbeState::Healthy)
                },
            )
            .await
    });
    observed.await.unwrap();
    let (announced, waiting) = oneshot::channel();
    let writer = inventory.clone();
    let pending = tokio::task::spawn_blocking(move || {
        let announced = Mutex::new(Some(announced));
        writer.publish_emergency_revocation(PLUGIN_ID, &revoked, "fixture revocation", || {
            if let Some(announced) = announced.lock().unwrap().take() {
                announced.send(()).unwrap();
            }
            false
        })
    });
    waiting.await.unwrap();
    assert_eq!(
        fence
            .run(
                BUDGET,
                || true,
                |_| async { panic!("a pending revocation must have priority") }
            )
            .await,
        (CheckSource::Observation, CheckStatus::Unavailable)
    );
    assert!(!pending.is_finished());
    release.send(()).unwrap();
    assert_eq!(
        probe.await.unwrap(),
        (CheckSource::Probe, CheckStatus::Healthy)
    );
    pending.await.unwrap().unwrap();
    assert_eq!(
        fence
            .run(
                BUDGET,
                || true,
                |_| async { panic!("revoked package must deny the RPC") }
            )
            .await,
        (CheckSource::Observation, CheckStatus::Unavailable)
    );
    let other = WorkerProbeFence::new(
        manager,
        inventory.dispatch_fence(PLUGIN_ID, replacement),
        lease,
    );
    assert_eq!(
        other
            .run(
                BUDGET,
                || true,
                |_| async { Ok(WorkerProbeState::Degraded) }
            )
            .await,
        (CheckSource::Probe, CheckStatus::Degraded)
    );
    fiber.dispose().await.unwrap();
}
