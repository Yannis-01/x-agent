use codeagent_plugin_agent_runtime::maintenance::{Maintenance, MaintenanceDispatch};
use std::time::Duration;
use tokio::sync::watch;

#[tokio::test]
async fn maintenance_drains_before_resuming_with_a_new_admission_fence() {
    let dispatch = MaintenanceDispatch::new();
    let mut maintenance = Maintenance::attach(Some(&dispatch)).unwrap();
    let (_stop, shutdown) = watch::channel(false);
    let old_fence = maintenance.signal(&shutdown);
    let mut drained = dispatch.begin_drain().unwrap();

    let command = maintenance.command().await;
    maintenance.apply(command, Duration::from_secs(5));
    assert!(*old_fence.borrow());
    assert!(!maintenance.serving());
    maintenance.finish_if_idle(false);
    assert!(matches!(
        drained.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
    ));
    maintenance.finish_if_idle(true);
    drained.await.unwrap().unwrap();

    let resume = async {
        let command = maintenance.command().await;
        maintenance.apply(command, Duration::from_secs(5));
    };
    let (result, ()) = tokio::join!(dispatch.resume(), resume);
    result.unwrap();
    assert!(maintenance.serving());
    assert!(*old_fence.borrow());
    assert!(!*maintenance.signal(&shutdown).borrow());
}
