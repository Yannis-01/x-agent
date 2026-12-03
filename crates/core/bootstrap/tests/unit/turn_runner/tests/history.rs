//! 多轮输入只包含按顺序完成的同分支消息对。

use super::*;
use agent_runtime_contracts::{
    ProviderConfigBinding, ProviderTurnScope, TurnContextReadError, TurnContextReader,
    TurnContextRequest, TurnDispatchRequest, TurnExecutionContext, TurnProviderBinding,
    TurnProviderVerificationError, TurnProviderVerifier,
};
use std::sync::atomic::AtomicUsize;

const THIRD: &str = "run-session-turn-3";
const FOURTH: &str = "run-session-turn-4";

fn context_for(turn: &str, max_context_bytes: usize) -> KernelContext {
    let mut context = context();
    context.call.turn_id = Some(turn.into());
    context.limits.max_context_bytes = max_context_bytes;
    context
}

#[tokio::test]
async fn turn_runner_uses_bound_context_and_rejects_its_retired_generation() {
    use crate::service::builtin_runtime::BuiltinRuntime;
    use crate::turn_runner::{TurnContextPlugin, TurnContextService};
    use cordis_rs::Service;

    let mut state = setup(&["sqlite first", "sqlite second"]).await;
    let mut runtime = BuiltinRuntime::new();
    let calls = Arc::new(AtomicUsize::default());
    let workspace_id = state
        .storage
        .as_ref()
        .unwrap()
        .load_turn_execution(FIRST)
        .unwrap()
        .unwrap()
        .workspace_id
        .into();
    let service = runtime
        .mount_service::<_, TurnContextService>(
            TurnContextPlugin,
            Arc::new(ContextBackend {
                calls: calls.clone(),
                workspace_id,
                store: state.storage.clone().unwrap(),
            }),
        )
        .await
        .unwrap();
    state.bind_turn_context(service);
    let provider = Provider::new([Ok(ModelAction::Final("done".into()))]);
    let gate = TextGate::default();
    let runner = TurnRunner::new(&provider, &gate);
    runner
        .run_active(&state, &FIRST.into(), context_for(FIRST, 1024))
        .await
        .unwrap();
    assert_eq!(
        provider.requests.lock().unwrap()[0],
        [
            KernelMessage::User("previous".into()),
            KernelMessage::Assistant("answer".into()),
            KernelMessage::User("bound input".into()),
        ]
    );
    runtime
        .unmount(&TurnContextService::NAME.into())
        .await
        .unwrap();
    assert!(matches!(
        runner
            .run_active(&state, &SECOND.into(), context_for(SECOND, 1024))
            .await,
        Err(TurnRunnerError::NoStorage)
    ));
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
}

struct ContextBackend {
    calls: Arc<AtomicUsize>,
    workspace_id: core_contracts::WorkspaceId,
    store: SqliteStore,
}

impl TurnProviderVerifier for ContextBackend {
    fn verify_credential_scope(
        &self,
        turn: &str,
        scope: Option<&str>,
    ) -> Result<(), TurnProviderVerificationError> {
        self.store.verify_credential_scope(turn, scope)
    }

    fn verify_provider_binding(
        &self,
        scope: &ProviderTurnScope<'_>,
        binding: Option<ProviderConfigBinding<'_>>,
        pin_if_missing: bool,
    ) -> Result<(), TurnProviderVerificationError> {
        self.store
            .verify_provider_binding(scope, binding, pin_if_missing)
    }
}

impl TurnContextReader for ContextBackend {
    fn check_execution_health(&self) -> Result<(), TurnContextReadError> {
        Ok(())
    }

    fn read_context(
        &self,
        request: TurnContextRequest<'_>,
    ) -> Result<Option<TurnExecutionContext>, TurnContextReadError> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        assert_eq!(request.turn_id.as_str(), FIRST);
        assert_eq!(request.session_id.unwrap().as_str(), SESSION);
        assert_eq!(request.subject_id.as_str(), "local-user");
        assert_eq!(request.max_context_bytes, 1024);
        Ok(Some(TurnExecutionContext {
            session_id: SESSION.into(),
            workspace_id: self.workspace_id.clone(),
            owner_id: "local-user".into(),
            state_version: 2,
            input: "bound input".into(),
            history: vec![["previous".into(), "answer".into()]],
            retry_budget_snapshot_json: None,
            effective_profile_json: None,
        }))
    }

    fn read_dispatch_binding(
        &self,
        _: TurnDispatchRequest<'_>,
    ) -> Result<Option<TurnProviderBinding>, TurnContextReadError> {
        unreachable!("此测试直接运行 Turn，不经过派发选版")
    }
}

#[tokio::test]
async fn models_receive_prior_completed_pairs_and_exclude_failed_turns() {
    let state = setup(&[
        "\u{0022}literal input\u{0022}",
        "failed",
        "third",
        "current",
    ])
    .await;
    let provider = Provider::new([
        Ok(ModelAction::Final("line 1\nline 2".into())),
        Err(ErrorCategory::Unavailable),
        Ok(ModelAction::Final("third answer".into())),
        Ok(ModelAction::Final("done".into())),
    ]);
    let gate = TextGate::default();
    let runner = TurnRunner::new(&provider, &gate);
    for turn in [FIRST, SECOND, THIRD, FOURTH] {
        let outcome = runner
            .run_active(&state, &turn.into(), context_for(turn, 1024))
            .await;
        assert_eq!(outcome.is_ok(), turn != SECOND);
    }
    assert_eq!(
        provider.requests.lock().unwrap()[3],
        [
            KernelMessage::User("\"literal input\"".into()),
            KernelMessage::Assistant("line 1\nline 2".into()),
            KernelMessage::User("third".into()),
            KernelMessage::Assistant("third answer".into()),
            KernelMessage::User("current".into()),
        ]
    );
}

#[tokio::test]
async fn byte_budget_keeps_latest_whole_pair_and_current_input() {
    let state = setup(&["older", "新", "more"]).await;
    let provider = Provider::new([
        Ok(ModelAction::Final("old answer".into())),
        Ok(ModelAction::Final("答".into())),
        Ok(ModelAction::Final("done".into())),
    ]);
    let gate = TextGate::default();
    let runner = TurnRunner::new(&provider, &gate);
    for (turn, budget) in [(FIRST, 1024), (SECOND, 1024), (THIRD, 13)] {
        runner
            .run_active(&state, &turn.into(), context_for(turn, budget))
            .await
            .unwrap();
    }
    assert_eq!(
        provider.requests.lock().unwrap()[2],
        [
            KernelMessage::User("新".into()),
            KernelMessage::Assistant("答".into()),
            KernelMessage::User("more".into()),
        ]
    );
}

#[tokio::test]
async fn completed_sibling_branch_is_excluded_even_in_the_same_session() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("history.sqlite");
    let state =
        setup_with_store(SqliteStore::open(&path).unwrap(), &["branch A", "branch B"]).await;
    let provider = Provider::new([
        Ok(ModelAction::Final("private branch answer".into())),
        Ok(ModelAction::Final("done".into())),
    ]);
    let gate = TextGate::default();
    let runner = TurnRunner::new(&provider, &gate);
    runner
        .run_active(&state, &FIRST.into(), context_for(FIRST, 1024))
        .await
        .unwrap();

    state
        .storage
        .as_ref()
        .unwrap()
        .create_branch(
            "sibling",
            SESSION,
            None,
            "fork",
            "default",
            "{}",
            "2026-11-22T00:00:00Z",
        )
        .unwrap();
    // 通过存储夹具模拟第二轮从另一分支提交，目前 HTTP 接纳只选择默认分支。
    let connection = rusqlite::Connection::open(path).unwrap();
    connection.execute_batch(
        "UPDATE turns SET branch_id = 'sibling' WHERE turn_id = 'run-session-turn-2';
         UPDATE messages SET branch_id = 'sibling'
         WHERE message_id = (SELECT input_message_id FROM turns WHERE turn_id = 'run-session-turn-2');"
    ).unwrap();
    runner
        .run_active(&state, &SECOND.into(), context_for(SECOND, 1024))
        .await
        .unwrap();
    assert_eq!(
        provider.requests.lock().unwrap()[1],
        [KernelMessage::User("branch B".into())]
    );
}
