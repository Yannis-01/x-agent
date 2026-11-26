//! 人工维护服务的代次退役与已接纳工作的收束。

use super::*;
use crate::service::{LocalService, plugin_admin_runtime::PluginAdminRegistry};
use cordis_kernel::Service;
use sha2::{Digest, Sha256};
use std::time::Duration;
use tokio::time::timeout;

struct Fixture {
    _directory: tempfile::TempDir,
    service: LocalService,
    store: SqliteStore,
    business: DetachedWrites,
    control: Arc<Control>,
}

async fn fixture() -> Fixture {
    let directory = tempfile::tempdir().unwrap();
    let mut service =
        LocalService::open(directory.path(), "127.0.0.1:0".parse().unwrap(), "launcher")
            .await
            .unwrap();
    let store = service.state.storage.clone().unwrap();
    let business = DetachedWrites::default();
    let config = ControlConfig {
        store: store.clone(),
        business: business.clone(),
        background: DetachedWrites::default(),
        dispatch: None,
        health: manual_health::Context::for_service(&service, PluginAdminRegistry::default(), None),
        data_dir: directory.path().to_owned(),
        backup_status: BackupStatus::default(),
        startup_settlement: None,
    };
    let control = service
        .runtime
        .mount_service::<_, Control>(ControlPlugin, config.into())
        .await
        .unwrap();
    Fixture {
        _directory: directory,
        service,
        store,
        business,
        control,
    }
}

fn command(id: &str) -> Command {
    Command {
        request_id: id.into(),
        idempotency_key: id.into(),
        expected_revision: 0,
        confirmation_token: None,
    }
}

#[tokio::test]
async fn cancelling_the_waiter_keeps_the_accepted_maintenance_transition_owned() {
    let Fixture {
        _directory,
        mut service,
        store,
        business,
        control,
    } = fixture().await;
    let write = business.admit().unwrap();
    let (token, _) = control
        .preview(Action::Enter, command("cancel-waiter"))
        .await
        .unwrap();
    let digest = hex::encode(Sha256::digest(token));
    let activity = control.admit().unwrap();
    let accepted = control.clone();
    let waiter = tokio::spawn(async move {
        accepted
            .apply(activity, Action::Enter, command("cancel-waiter"), digest)
            .await
    });
    timeout(Duration::from_secs(3), async {
        while store.operator_maintenance_state().unwrap().phase != Phase::Draining {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    waiter.abort();
    assert!(waiter.await.unwrap_err().is_cancelled());
    let id = Control::NAME.into();
    let retirement = service.runtime.unmount(&id);
    tokio::pin!(retirement);
    assert!(
        timeout(Duration::from_millis(50), &mut retirement)
            .await
            .is_err()
    );
    drop(write);
    assert!(
        timeout(Duration::from_secs(3), retirement)
            .await
            .unwrap()
            .unwrap()
    );
    assert_eq!(
        store.operator_maintenance_state().unwrap().phase,
        Phase::Maintenance
    );
}

#[tokio::test]
async fn retirement_waits_for_an_accepted_transition_and_rejects_new_operations() {
    let Fixture {
        _directory,
        mut service,
        store,
        business,
        control,
    } = fixture().await;
    let write = business.admit().unwrap();
    let (_unused, _) = control
        .preview(Action::Enter, command("unused"))
        .await
        .unwrap();
    let (token, _) = control
        .preview(Action::Enter, command("enter"))
        .await
        .unwrap();
    let digest = hex::encode(Sha256::digest(token));
    let activity = control.admit().unwrap();
    let accepted = control.clone();
    let enter = tokio::spawn(async move {
        accepted
            .apply(activity, Action::Enter, command("enter"), digest)
            .await
    });
    timeout(Duration::from_secs(3), async {
        while store.operator_maintenance_state().unwrap().phase != Phase::Draining {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();

    let id = Control::NAME.into();
    let retirement = service.runtime.unmount(&id);
    tokio::pin!(retirement);
    tokio::select! {
        () = tokio::time::sleep(Duration::from_secs(3)) => panic!("retirement did not close admission within the deadline"),
        result = &mut retirement => panic!("draining operation finished early: {result:?}"),
        () = async { while control.is_active() { tokio::task::yield_now().await; } } => {}
    }
    assert!(matches!(control.status().await, Err(Failure::Unavailable)));
    assert!(matches!(
        control.preview(Action::Enter, command("late")).await,
        Err(Failure::Unavailable)
    ));
    assert!(matches!(control.admit(), Err(Failure::Unavailable)));
    drop(write);
    assert_eq!(
        timeout(Duration::from_secs(3), enter)
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .phase,
        Phase::Maintenance
    );
    assert!(retirement.await.unwrap());
    assert!(matches!(
        control.preview(Action::Enter, command("unused")).await,
        Err(Failure::Unavailable)
    ));
    assert_eq!(store.operator_maintenance_state().unwrap().revision, 1);
}

#[tokio::test]
async fn retirement_waits_for_an_external_maintenance_write_permit() {
    let Fixture {
        _directory,
        mut service,
        store,
        business,
        control,
    } = fixture().await;
    store
        .begin_operator_maintenance(OperatorMaintenanceCommand {
            request_id: "enter",
            idempotency_key: "enter",
            expected_revision: 0,
            action: Action::Enter,
            token_digest: &"0".repeat(64),
        })
        .unwrap();
    store.complete_operator_maintenance(1).unwrap();
    business.pause();
    let marker = MaintenanceWrite(business.paused_epoch().unwrap());
    let permit = control.guard_write(marker).await.unwrap();

    let id = Control::NAME.into();
    let retirement = service.runtime.unmount(&id);
    tokio::pin!(retirement);
    tokio::select! {
        () = tokio::time::sleep(Duration::from_secs(3)) => panic!("retirement did not close admission within the deadline"),
        result = &mut retirement => panic!("privileged write was not held: {result:?}"),
        () = async { while control.is_active() { tokio::task::yield_now().await; } } => {}
    }
    drop(permit);
    assert!(retirement.await.unwrap());
    assert!(control.guard_write(marker).await.is_none());
}
