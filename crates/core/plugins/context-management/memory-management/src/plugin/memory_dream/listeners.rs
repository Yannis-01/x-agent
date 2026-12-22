//! Event listeners for memory-dream.

use std::io;

use agent_runtime_contracts::services::execution_and_scheduling::events::LoopLifecycleWaterfall;
use agent_runtime_contracts::services::execution_and_scheduling::{
    LoopLifecycleHook, LoopLifecycleStage,
};
use cordis_plugin_sdk::{Listener, ListenerOptions, PluginRunContext};

use super::scheduler::{self, DreamScheduleDeps};

fn is_subagent_context(hook: &LoopLifecycleHook) -> bool {
    let context = &hook.payload.agent_context;
    context.agent_kind.is_some() || context.parent_agent_id.is_some()
}

/// Register the turn-end dream scheduling listener.
pub(super) fn register_turn_listener(
    context: &PluginRunContext,
    deps: DreamScheduleDeps,
    non_interactive: bool,
) -> io::Result<()> {
    if non_interactive {
        return Ok(());
    }
    let spawn_context = context.clone();
    context
        .on(
            Listener::<LoopLifecycleWaterfall>::around(move |_, args: LoopLifecycleHook, next| {
                let deps = deps.clone();
                let spawn_context = spawn_context.clone();
                Box::pin(async move {
                    if matches!(args.stage, LoopLifecycleStage::AfterTurnEnd)
                        && !is_subagent_context(&args)
                    {
                        let session_id = args.session_id.to_string();
                        let directory = deps
                            .sessions
                            .as_ref()
                            .and_then(|service| service.api.get_cwd(&args.session_id).ok())
                            .map(|path| path.to_string_lossy().into_owned())
                            .unwrap_or_default();
                        spawn_schedule(&spawn_context, deps, session_id, directory);
                    }
                    next.run(args).await
                })
            })
            .options(ListenerOptions::global()),
        )
        .map_err(io::Error::other)?;
    Ok(())
}

fn spawn_schedule(
    context: &PluginRunContext,
    deps: DreamScheduleDeps,
    session_id: String,
    directory: String,
) {
    // Own the task under the plugin generation so cancellation/dispose drops
    // the in-flight dream future and runs its rollback/abort guard.
    if context
        .spawn_task(async move {
            scheduler::run_schedule(&deps, session_id, directory).await;
        })
        .is_err()
    {
        tracing::debug!(
            target: "codeagent_memory_dream",
            "memory_dream_schedule_task_rejected"
        );
    }
}
