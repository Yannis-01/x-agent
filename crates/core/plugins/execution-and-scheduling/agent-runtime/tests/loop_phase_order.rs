use agent_runtime_contracts::execution_and_scheduling::{
    InputOrigin, LoopInput, LoopLimits, LoopOutcome, Prompt,
};
use agent_runtime_contracts::services::execution_and_scheduling::{LoopFactory, LoopHandle};
use codeagent_plugin_agent_runtime::v2::loop_runtime::{HookFuture, LoopContext, LoopExtension};
use std::sync::{Arc, Mutex};

#[path = "support/loop_services.rs"]
mod loop_services;

#[derive(Default)]
struct TurnHooks(Mutex<Vec<&'static str>>);

impl LoopExtension for TurnHooks {
    fn turn_end<'a>(&'a self, _: &'a mut LoopContext) -> HookFuture<'a, ()> {
        self.0.lock().unwrap().push("turn_end");
        Box::pin(async { Ok(()) })
    }

    fn finalize<'a>(&'a self, _: &'a mut LoopContext) -> HookFuture<'a, ()> {
        self.0.lock().unwrap().push("finalize");
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn turn_end_precedes_finalize() {
    let hooks = Arc::new(TurnHooks::default());
    let input = LoopInput {
        is_mute: None,
        runtime_id: "runtime".into(),
        session_id: "session".into(),
        agent_instance_id: "agent".into(),
        submission_id: "submission".into(),
        run_id: "run".into(),
        agent_context: Default::default(),
        prompt: Prompt::text("hello"),
        cancellation: Default::default(),
        origin: InputOrigin::User,
        limits: LoopLimits::default(),
    };
    let (_runtime, plugin_ctx) =
        loop_services::model_context(loop_services::final_answer_model()).await;
    let report = codeagent_plugin_agent_runtime::DefaultLoopFactory::default()
        .with_plugin_ctx(plugin_ctx)
        .with_extension(hooks.clone())
        .create(input)
        .unwrap()
        .run()
        .await;
    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert!(report.turns[0].finalize_complete);
    assert_eq!(*hooks.0.lock().unwrap(), ["turn_end", "finalize"]);
}
