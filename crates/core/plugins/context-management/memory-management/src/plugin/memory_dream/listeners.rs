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
    context
        .on(
            Listener::<LoopLifecycleWaterfall>::around(move |_, args: LoopLifecycleHook, next| {
                let deps = deps.clone();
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
                        spawn_schedule(deps, session_id, directory);
                    }
                    next.run(args).await
                })
            })
            .options(ListenerOptions::global()),
        )
        .map_err(io::Error::other)?;
    Ok(())
}

fn spawn_schedule(deps: DreamScheduleDeps, session_id: String, directory: String) {
    tokio::spawn(async move {
        scheduler::run_schedule(&deps, session_id, directory).await;
    });
}
