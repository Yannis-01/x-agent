//! 验证 Turn 原子提交接口只使用当前装配的可信代次。

use super::*;
use codeagent_plugin_agent_runtime::v1::agent_loop::{Budget, TurnMachine};
use codeagent_plugin_session_management::storage::SqliteStore;
use cordis_rs::sdk::PropertyContextExt as _;
use cordis_rs::{PreparedPlugin, Runtime};
use core_contracts::{TurnControlKind, TurnState};
use std::sync::atomic::{AtomicUsize, Ordering};

#[tokio::test]
async fn retired_turn_service_does_not_fall_back_to_sqlite() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let backend = Arc::new(FixtureBackend::default());
    let fiber = context
        .spawn(PreparedPlugin::prepare(TurnLifecyclePlugin, backend.clone()).unwrap())
        .await
        .unwrap();
    let mut state = ServerState::with_storage(SqliteStore::open_in_memory().unwrap());
    state.bind_turn_lifecycle(
        context
            .reflect()
            .get::<TurnLifecycleService>(cordis_rs::ServiceVisibility::Published)
            .unwrap()
            .unwrap(),
    );
    let control = TurnControlCommand {
        turn_id: "turn",
        request_id: "request",
        idempotency_key: "idem",
        expected_version: 2,
        kind: TurnControlKind::Resume,
    };

    assert!(matches!(
        retry_control(&state, control),
        Err(TurnPersistenceError::Storage(StorageError::WriteContention))
    ));
    assert_eq!(backend.read_count.load(Ordering::Relaxed), 1);

    let machine = running_machine();
    assert!(matches!(
        crate::side_effects::reconcile_unresolved(&state, &machine).await,
        Err(crate::turn_runner::TurnRunnerError::Storage(
            StorageError::WriteContention
        ))
    ));
    assert_eq!(backend.pending_checks.load(Ordering::Relaxed), 1);

    fiber.dispose().await.unwrap();
    // 保留原 Service 句柄的业务状态不能越过代次门禁直接访问 SQLite。
    assert!(matches!(
        retry_control(&state, control),
        Err(TurnPersistenceError::Storage(StorageError::Recovery(_)))
    ));
    assert_eq!(backend.read_count.load(Ordering::Relaxed), 1);
    assert!(matches!(
        crate::side_effects::reconcile_unresolved(&state, &machine).await,
        Err(crate::turn_runner::TurnRunnerError::Storage(
            StorageError::Recovery(_)
        ))
    ));
    assert_eq!(backend.pending_checks.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn unresolved_invocation_uses_one_managed_backend_for_read_and_reconcile() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let backend = Arc::new(FixtureBackend {
        has_pending: true,
        ..FixtureBackend::default()
    });
    let fiber = context
        .spawn(PreparedPlugin::prepare(TurnLifecyclePlugin, backend.clone()).unwrap())
        .await
        .unwrap();
    let mut state = ServerState::with_storage(SqliteStore::open_in_memory().unwrap());
    state.bind_turn_lifecycle(
        context
            .reflect()
            .get::<TurnLifecycleService>(cordis_rs::ServiceVisibility::Published)
            .unwrap()
            .unwrap(),
    );
    {
        let mut app = state.app.lock().unwrap();
        app.restore_session("session".into());
        app.restore_turn("session".into(), "turn".into(), TurnState::Running, 2)
            .unwrap();
    }
    let machine = running_machine();

    assert!(
        crate::side_effects::reconcile_unresolved(&state, &machine)
            .await
            .unwrap()
    );
    assert_eq!(backend.pending_checks.load(Ordering::Relaxed), 1);
    assert_eq!(backend.reconciliations.load(Ordering::Relaxed), 1);
    {
        let state = state.app.lock().unwrap();
        assert_eq!(
            state.turn(&"turn".into()).unwrap().state,
            TurnState::Reconcile
        );
    }
    fiber.dispose().await.unwrap();
}

fn running_machine() -> TurnMachine {
    let mut machine = TurnMachine::new("turn".into(), Budget::new(5, 0));
    machine
        .transition_path(&[TurnState::Admitted, TurnState::Running])
        .unwrap();
    machine
}

#[derive(Default)]
struct FixtureBackend {
    read_count: AtomicUsize,
    pending_checks: AtomicUsize,
    has_pending: bool,
    reconciliations: AtomicUsize,
}

impl TurnLifecycleStore for FixtureBackend {
    fn find_control(
        &self,
        _: TurnControlCommand<'_>,
    ) -> Result<Option<TurnControlReceipt>, TurnLifecycleError> {
        self.read_count.fetch_add(1, Ordering::Relaxed);
        Err(TurnLifecycleError::new(
            TurnLifecycleErrorKind::WriteContention,
        ))
    }

    fn pending_external_invocation(
        &self,
        turn_id: &str,
        version: i64,
    ) -> Result<bool, TurnLifecycleError> {
        self.pending_checks.fetch_add(1, Ordering::Relaxed);
        assert_eq!(turn_id, "turn");
        assert_eq!(version, 2);
        if self.has_pending {
            return Ok(true);
        }
        Err(TurnLifecycleError::new(
            TurnLifecycleErrorKind::WriteContention,
        ))
    }

    fn commit_control(
        &self,
        _: TurnControlCommand<'_>,
        _: DurableTurnTransition<'_>,
        _: Option<DurableTurnTransition<'_>>,
    ) -> Result<(), TurnLifecycleError> {
        unreachable!("回执查询不能入库")
    }

    fn commit_completion(
        &self,
        _: DurableTurnTransition<'_>,
        _: Option<DurableTurnTransition<'_>>,
        _: Option<&str>,
    ) -> Result<(), TurnLifecycleError> {
        unreachable!("回执查询不能完成 Turn")
    }

    fn commit_runtime_transition(
        &self,
        transition: DurableTurnTransition<'_>,
        promotion: Option<DurableTurnTransition<'_>>,
    ) -> Result<(), TurnLifecycleError> {
        assert!(self.has_pending);
        assert_eq!(transition.turn_id, "turn");
        assert_eq!(transition.before.version, 2);
        assert_eq!(transition.after.state, TurnState::Reconcile);
        assert!(promotion.is_none());
        self.reconciliations.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}
