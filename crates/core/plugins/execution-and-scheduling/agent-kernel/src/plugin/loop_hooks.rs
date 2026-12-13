//! Cordis delivery of the existing v2 Loop extension contracts.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use agent_runtime_contracts::execution_and_scheduling::{Continuation, LoopPayload};
use agent_runtime_contracts::services::execution_and_scheduling::events::{EventEnvelope, SOURCE};
use agent_runtime_contracts::services::execution_and_scheduling::{
    LoopContinuationInput, LoopContinuationWaterfall, LoopLifecycleHook, LoopLifecycleWaterfall,
    LoopPhaseHook, LoopPhaseWaterfall, LoopStage, LoopStageEvent, LoopStageNotification,
};
use cordis_plugin_sdk::{Event as _, PluginRunContext};
use core_contracts::TurnId;
use futures_util::future::BoxFuture;

use crate::r#loop::{LoopHookDecision, LoopHooks, LoopHostContext};

static EVENT_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// Adapter preserving the v2 event names, payloads and waterfall ordering.
pub(crate) struct CordisLoopHooks {
    ctx: PluginRunContext,
}

impl CordisLoopHooks {
    pub(crate) fn new(ctx: PluginRunContext) -> Self {
        Self { ctx }
    }
}

fn adopt(payload: LoopPayload) -> LoopHookDecision {
    let stop = payload.stop_signal.clone().map(|signal| signal.stop_reason);
    LoopHookDecision { payload, stop }
}

impl LoopHooks for CordisLoopHooks {
    fn lifecycle<'a>(
        &'a self,
        hook: LoopLifecycleHook,
    ) -> BoxFuture<'a, Result<LoopHookDecision, String>> {
        Box::pin(async move {
            self.ctx
                .waterfall::<LoopLifecycleWaterfall, _, _>(
                    hook,
                    |args| async move { Ok(args.payload) },
                )
                .await
                .map(adopt)
                .map_err(|error| error.to_string())
        })
    }

    fn phase<'a>(&'a self, hook: LoopPhaseHook) -> BoxFuture<'a, Result<LoopHookDecision, String>> {
        Box::pin(async move {
            self.ctx
                .waterfall::<LoopPhaseWaterfall, _, _>(hook, |args| async move { Ok(args.payload) })
                .await
                .map(adopt)
                .map_err(|error| error.to_string())
        })
    }

    fn continuation<'a>(
        &'a self,
        input: LoopContinuationInput,
    ) -> BoxFuture<'a, Result<Continuation, String>> {
        Box::pin(async move {
            self.ctx
                .waterfall::<LoopContinuationWaterfall, _, _>(input, |_| async {
                    Ok(Continuation::default())
                })
                .await
                .map_err(|error| error.to_string())
        })
    }

    fn stage<'a>(
        &'a self,
        stage: LoopStage,
        context: LoopHostContext,
        turn_id: Option<TurnId>,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let notification = LoopStageNotification {
                session_id: context.session_id.clone(),
                run_id: agent_runtime_contracts::execution_and_scheduling::RunId::new(
                    context.run_id.as_str().to_owned(),
                ),
                turn_id,
                stage,
            };
            let _ = self.ctx.emit::<LoopStageEvent>(notification);
        })
    }
}

fn event_id() -> String {
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0);
    let pid = u64::from(std::process::id() & 0x0FFF);
    let sequence = EVENT_SEQUENCE.fetch_add(1, Ordering::Relaxed) & ((1u64 << 62) - 1);
    let high = (ms << 16) | (0x7 << 12) | pid;
    let low = (0b10u64 << 62) | sequence;
    format!(
        "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
        high >> 32,
        (high >> 16) & 0xFFFF,
        high & 0xFFFF,
        low >> 48,
        low & 0xFFFF_FFFF_FFFF
    )
}

fn timestamp() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}
