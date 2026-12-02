//! 验证审批检查点在新内核实例上的安全续跑边界。

use super::*;
use crate::v1::agent_loop::{CheckpointError, CheckpointSealKey};

async fn checkpoint(ctx: &KernelContext) -> TurnCheckpoint {
    let provider = ScriptedProvider::new([reply(tool("call-1"), 73)]);
    let gateway = TextGateway {
        require_approval: true,
        ..TextGateway::default()
    };
    let kernel = Kernel::new(&provider, &gateway);
    let KernelOutcome::WaitingApproval { checkpoint, .. } = kernel
        .run_turn(&mut running(3, 1), input(), ctx)
        .await
        .unwrap()
    else {
        panic!("expected paused turn");
    };
    checkpoint
}

fn waiting() -> TurnMachine {
    let mut turn = running(3, 1);
    turn.transition(TurnState::WaitingApproval).unwrap();
    turn
}

#[tokio::test]
async fn sealed_checkpoint_restores_consumed_budget_and_rechecks_gateway() {
    let ctx = context();
    let key = CheckpointSealKey::new([47; 32]);
    let encoded = checkpoint(&ctx).await.encode(&key).unwrap();
    assert!(!encoded.contains("cancellation_token"));
    let decoded = TurnCheckpoint::decode(&key, &encoded).unwrap();
    assert_eq!(decoded.usage().output_tokens, 73);

    let mut turn = waiting();
    decoded.validate_waiting(&turn, &ctx).unwrap();
    turn.transition(TurnState::Running).unwrap();
    let provider = ScriptedProvider::new([reply(ModelAction::Final("done".into()), 7)]);
    let gateway = TextGateway {
        require_approval: true,
        ..TextGateway::default()
    };
    let result = Kernel::new(&provider, &gateway)
        .continue_turn(&mut turn, decoded, &ctx)
        .await;
    assert!(
        matches!(result, Ok(KernelOutcome::Completed { usage, .. }) if usage.output_tokens == 80)
    );
    assert_eq!(*provider.allowances.lock().unwrap(), [(27, 100)]);
    assert_eq!(
        *gateway.authorizations.lock().unwrap(),
        [Some("approval-1".into())]
    );
    assert_eq!(
        (turn.budget.used_steps, turn.budget.used_tool_calls),
        (2, 1)
    );
}

#[tokio::test]
async fn sealed_checkpoint_detects_wrong_key_body_changes_and_schema_changes() {
    let key = CheckpointSealKey::new([31; 32]);
    let encoded = checkpoint(&context()).await.encode(&key).unwrap();
    assert_eq!(
        TurnCheckpoint::decode(&CheckpointSealKey::new([55; 32]), &encoded).unwrap_err(),
        CheckpointError::Integrity
    );
    let changed_body = encoded.replace("summarize", "do different work");
    assert_ne!(changed_body, encoded);
    assert_eq!(
        TurnCheckpoint::decode(&key, &changed_body).unwrap_err(),
        CheckpointError::Integrity
    );
    let changed_schema = encoded.replace(r#""schema_version":1"#, r#""schema_version":99"#);
    assert_ne!(changed_schema, encoded);
    assert_eq!(
        TurnCheckpoint::decode(&key, &changed_schema).unwrap_err(),
        CheckpointError::Incompatible
    );
}

#[tokio::test]
async fn persisted_checkpoint_cannot_change_turn_version_budget_or_plugin() {
    let key = CheckpointSealKey::new([31; 32]);
    let mut ctx = context();
    ctx.call.plugin_id = Some("text-plugin".into());
    ctx.call.plugin_version = Some("1.0.0".into());
    let encoded = checkpoint(&ctx).await.encode(&key).unwrap();
    let decoded = TurnCheckpoint::decode(&key, &encoded).unwrap();
    let mut turned = waiting();
    turned.state_version += 1;
    assert!(decoded.validate_waiting(&turned, &ctx).is_err());
    let mut raised_budget = waiting();
    raised_budget.budget.max_steps += 1;
    assert!(decoded.validate_waiting(&raised_budget, &ctx).is_err());
    ctx.call.plugin_version = Some("2.0.0".into());
    assert!(decoded.validate_waiting(&waiting(), &ctx).is_err());
}

#[tokio::test]
async fn persisted_approval_rejects_incomplete_request_before_turn_transition() {
    let key = CheckpointSealKey::new([31; 32]);
    let mut ctx = context();
    let encoded = checkpoint(&ctx).await.encode(&key).unwrap();
    let decoded = TurnCheckpoint::decode(&key, &encoded).unwrap();
    let mut torn = waiting();
    torn.budget.consume_step().unwrap();
    assert_eq!(
        decoded.validate_waiting(&torn, &ctx),
        Err(CheckpointError::Conflict)
    );
    ctx.call.trace_id = "".into();
    assert_eq!(
        decoded.validate_waiting(&waiting(), &ctx),
        Err(CheckpointError::Conflict)
    );
}

#[tokio::test]
async fn checkpoint_cannot_encode_an_unpinned_plugin() {
    let key = CheckpointSealKey::new([31; 32]);
    let mut ctx = context();
    ctx.call.plugin_id = Some("text-plugin".into());
    assert_eq!(
        checkpoint(&ctx).await.encode(&key),
        Err(CheckpointError::Malformed)
    );
}
