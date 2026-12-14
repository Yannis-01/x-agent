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

use codeagent_plugin_agent_runtime::dispatch_supervisor::{
    DispatchApprovals, DispatchBackend, DispatchFailure, DispatchOutcome, DispatchResult,
    DispatchTurn, supervise,
};
use core_contracts::{CancellationToken, SessionId, TurnId};
use std::{future::pending, io};
use tokio::{sync::mpsc, time::timeout};

#[derive(Clone)]
struct Turn(SessionId, TurnId);

impl DispatchTurn for Turn {
    fn session(&self) -> &SessionId {
        &self.0
    }
    fn id(&self) -> &TurnId {
        &self.1
    }
    fn version(&self) -> i64 {
        1
    }
    fn running(&self) -> bool {
        true
    }
    fn waiting_approval(&self) -> bool {
        false
    }
}

struct Backend(mpsc::UnboundedSender<(Turn, CancellationToken)>);

impl DispatchBackend for Backend {
    type Turn = Turn;
    type Approval = ();
    type Pending = ();
    type Renewal = ();

    fn faulted(&self) -> bool {
        false
    }

    fn active(&self) -> io::Result<Option<Vec<Turn>>> {
        Ok(Some(vec![
            Turn("first".into(), "1".into()),
            Turn("first".into(), "2".into()),
            Turn("second".into(), "3".into()),
        ]))
    }

    async fn execute(
        &self,
        turn: Turn,
        mut shutdown: watch::Receiver<bool>,
        cancel: CancellationToken,
        approval: Option<()>,
    ) -> (Turn, Option<()>, DispatchOutcome<()>) {
        self.0.send((turn.clone(), cancel)).unwrap();
        assert!(shutdown.wait_for(|stop| *stop).await.is_ok());
        let result =
            DispatchResult::Failed(DispatchFailure::Other(io::Error::other("fixture failure")));
        (turn, approval, result.into_outcome(false))
    }

    async fn renew(&self, _: (), _: watch::Receiver<bool>) {
        unreachable!()
    }
    fn reject_renewal(&self, _: ()) {
        unreachable!()
    }
}

struct NoApprovals;
impl DispatchApprovals<Turn, ()> for NoApprovals {
    fn pending(&self) -> bool {
        false
    }
    fn scan(&mut self, _: &[Turn]) {}
    fn disposition(&self, _: &Turn) -> Option<()> {
        None
    }
    async fn complete(&mut self) {
        pending().await
    }
    async fn drain(&mut self) {}
}

#[tokio::test]
async fn maintenance_and_shutdown_stop_discovery_and_report_the_same_completion_failure() {
    for maintenance in [false, true] {
        timeout(Duration::from_secs(5), async {
            let control = std::sync::Arc::new(MaintenanceDispatch::new());
            let (stop, shutdown) = watch::channel(false);
            let (tx, mut executions) = mpsc::unbounded_channel();
            let attached = control.clone();
            let supervisor = tokio::spawn(async move {
                supervise(
                    &Backend(tx),
                    NoApprovals,
                    Some(&attached),
                    None,
                    shutdown,
                    Duration::from_secs(1),
                )
                .await
            });
            let (first, _) = executions.recv().await.unwrap();
            let (second, _) = executions.recv().await.unwrap();
            assert_ne!(first.0, second.0);
            if maintenance {
                let error = control.begin_drain().unwrap().await.unwrap().unwrap_err();
                assert_eq!(error.to_string(), "fixture failure");
                assert!(matches!(
                    executions.try_recv(),
                    Err(mpsc::error::TryRecvError::Empty)
                ));
                stop.send(true).unwrap();
                supervisor.await.unwrap().unwrap();
            } else {
                stop.send(true).unwrap();
                assert_eq!(
                    supervisor.await.unwrap().unwrap_err().to_string(),
                    "fixture failure"
                );
            }
            assert!(executions.recv().await.is_none());
        })
        .await
        .unwrap();
    }
}
