//! 固定主库停写、进程停止以及实例锁释放的顺序。

use super::*;
use cordis_rs::{PreparedPlugin, Runtime};
use std::time::Duration;
use tokio::{sync::oneshot, time::timeout};

#[tokio::test]
async fn primary_fault_stops_wasi_probes_but_only_explicit_shutdown_stops_workers() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().join("private");
    codeagent_plugin_session_management::storage::create_private_managed_directory(&data).unwrap();
    let lease = Arc::new(crate::service::lock_data_dir(&data).unwrap());
    let (primary, primary_signal) = watch::channel(false);
    let (checked, check_worker) = oneshot::channel();
    let (worker_observed, worker_ready) = oneshot::channel();
    let (worker_stopping, worker_stop) = oneshot::channel();
    let (release, worker_release) = oneshot::channel();
    let worker_config = WorkerSupervisionConfig {
        installed: Some(Box::new(move |mut stop| {
            async move {
                check_worker.await.unwrap();
                assert!(!*stop.borrow());
                worker_observed.send(()).unwrap();
                stop.wait_for(|value| *value).await.unwrap();
                worker_stopping.send(()).unwrap();
                worker_release.await.unwrap();
                Ok(())
            }
            .boxed()
        })),
        managed: None,
        lease: lease.clone(),
    };
    let workers = context
        .spawn(PreparedPlugin::prepare(WorkerSupervisionPlugin, worker_config).unwrap())
        .await
        .unwrap();
    let worker = context.get::<WorkerSupervisionService>().unwrap();
    let (wasi_stopping, wasi_stop) = oneshot::channel();
    let (release_probe, probe_release) = oneshot::channel();
    let wasi_config = WasiHealthConfig {
        job: Box::new(move |mut stop| {
            async move {
                stop.wait_for(|value| *value).await.unwrap();
                wasi_stopping.send(()).unwrap();
                probe_release.await.unwrap();
                Ok(())
            }
            .boxed()
        }),
        primary: primary_signal,
        lease,
    };
    let wasi = context
        .spawn(PreparedPlugin::prepare(WasiHealthPlugin, wasi_config).unwrap())
        .await
        .unwrap();
    let health = context.get::<WasiHealthService>().unwrap();

    primary.send_replace(true);
    timeout(Duration::from_secs(2), wasi_stop)
        .await
        .unwrap()
        .unwrap();
    checked.send(()).unwrap();
    timeout(Duration::from_secs(2), worker_ready)
        .await
        .unwrap()
        .unwrap();
    assert!(crate::service::lock_data_dir(&data).is_err());
    let stop = tokio::spawn(async move {
        worker
            .call_async(|worker, _| async move { worker.stop_and_join().await })
            .await
            .unwrap()
    });
    timeout(Duration::from_secs(2), worker_stop)
        .await
        .unwrap()
        .unwrap();
    assert!(!stop.is_finished());
    assert!(crate::service::lock_data_dir(&data).is_err());
    release.send(()).unwrap();
    stop.await.unwrap().unwrap();
    workers.dispose().await.unwrap();
    assert!(crate::service::lock_data_dir(&data).is_err());
    release_probe.send(()).unwrap();
    health
        .call_async(|health, _| async move { health.stop_and_join().await })
        .await
        .unwrap()
        .unwrap();
    wasi.dispose().await.unwrap();
    assert!(crate::service::lock_data_dir(&data).is_ok());
}

#[tokio::test]
async fn retiring_worker_supervision_waits_for_both_jobs_even_if_one_fails() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().join("private");
    codeagent_plugin_session_management::storage::create_private_managed_directory(&data).unwrap();
    let lease = Arc::new(crate::service::lock_data_dir(&data).unwrap());
    let (entered, waiting) = oneshot::channel();
    let (release, released) = oneshot::channel();
    let config = WorkerSupervisionConfig {
        installed: Some(Box::new(|_| {
            async move { Err(io::Error::other("fixed worker shutdown failed")) }.boxed()
        })),
        managed: Some(Box::new(move |mut stop| {
            async move {
                stop.wait_for(|value| *value).await.unwrap();
                entered.send(()).unwrap();
                released.await.unwrap();
                Ok(())
            }
            .boxed()
        })),
        lease,
    };
    let fiber = context
        .spawn(PreparedPlugin::prepare(WorkerSupervisionPlugin, config).unwrap())
        .await
        .unwrap();
    // Join the retiring backend itself; a ServiceRef would reject the call before its drain runs.
    let service = context
        .get::<WorkerSupervisionService>()
        .unwrap()
        .trace(context.clone())
        .original()
        .clone();
    let retiring = tokio::spawn(async move { fiber.dispose().await.unwrap() });
    timeout(Duration::from_secs(2), waiting)
        .await
        .unwrap()
        .unwrap();
    let explicit = tokio::spawn(async move { service.stop_and_join().await });
    assert!(crate::service::lock_data_dir(&data).is_err());
    assert!(!retiring.is_finished());
    assert!(!explicit.is_finished());
    release.send(()).unwrap();
    let report = retiring.await.unwrap();
    assert_eq!(report.cleanup_failures.len(), 1);
    assert!(explicit.await.unwrap().is_err());
    assert!(crate::service::lock_data_dir(&data).is_ok());
}

#[tokio::test]
async fn dropping_runtime_joins_scheduler_before_stopping_worker() {
    use crate::{
        ServerState,
        service::{
            builtin_runtime::BuiltinRuntime,
            scheduler_plugin::{SchedulerPlugin, SchedulerService},
        },
    };

    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().join("private");
    codeagent_plugin_session_management::storage::create_private_managed_directory(&data).unwrap();
    let lease = Arc::new(crate::service::lock_data_dir(&data).unwrap());
    let mut runtime = BuiltinRuntime::new().with_instance_lock(lease.clone());
    let (worker_stopping, mut worker_stop) = oneshot::channel();
    runtime
        .mount_service::<_, WorkerSupervisionService>(
            WorkerSupervisionPlugin,
            WorkerSupervisionConfig {
                installed: Some(Box::new(move |mut stop| {
                    async move {
                        stop.wait_for(|value| *value).await.unwrap();
                        worker_stopping.send(()).unwrap();
                        Ok(())
                    }
                    .boxed()
                })),
                managed: None,
                lease: lease.clone(),
            },
        )
        .await
        .unwrap();

    let (turn_draining, turn_drain) = oneshot::channel();
    let (release, drained) = oneshot::channel();
    let scheduler = runtime
        .mount_service::<_, SchedulerService>(
            SchedulerPlugin::new(),
            (
                Box::new(move |_, mut stop| {
                    async move {
                        stop.wait_for(|value| *value).await.unwrap();
                        turn_draining.send(()).unwrap();
                        drained.await.unwrap();
                        Ok(())
                    }
                    .boxed()
                }),
                Duration::from_secs(5),
            ),
        )
        .await
        .unwrap();
    let (_primary, primary_signal) = watch::channel(false);
    scheduler
        .start(
            crate::service::scheduler_plugin::SchedulerInput {
                state: ServerState::default(),
                maintenance_dispatch: None,
            },
            primary_signal,
            lease,
        )
        .unwrap();
    drop(runtime);

    timeout(Duration::from_secs(2), turn_drain)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        worker_stop.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    );
    assert!(crate::service::lock_data_dir(&data).is_err());
    release.send(()).unwrap();
    timeout(Duration::from_secs(2), worker_stop)
        .await
        .unwrap()
        .unwrap();
    timeout(Duration::from_secs(2), async {
        while crate::service::lock_data_dir(&data).is_err() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .unwrap();
}
