use super::LoopContext;
use core_contracts::RunId;
use futures_util::future::BoxFuture;

pub type HookFuture<'a, T> = BoxFuture<'a, Result<T, String>>;

use core_contracts::execution_and_scheduling::{Continuation, LoopEvent, Phase, PhaseResult};
/// Hooks run serially in priority and insertion order. Successful hooks leave
/// their edits in the run context for the next hook and phase.
pub trait LoopExtension: Send + Sync {
    fn priority(&self) -> i32 {
        0
    }
    fn turn_start<'a>(&'a self, _: &'a mut LoopContext) -> HookFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn before<'a>(&'a self, _: Phase, _: &'a mut LoopContext) -> HookFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn after<'a>(&'a self, _: Phase, _: PhaseResult, _: &'a mut LoopContext) -> HookFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn finalize<'a>(&'a self, _: &'a mut LoopContext) -> HookFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn turn_end<'a>(&'a self, _: &'a mut LoopContext) -> HookFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn event<'a>(&'a self, _: LoopEvent, _: &'a LoopContext) -> HookFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn continuation<'a>(&'a self, _: &'a mut LoopContext) -> HookFuture<'a, Continuation> {
        Box::pin(async { Ok(Continuation::default()) })
    }
}

/// Resources registered by turn hooks can outlive the calling delegate until abort cleanup.
pub trait CleanupListener: Send + Sync {
    fn cleanup<'a>(&'a self, run_id: &'a RunId) -> HookFuture<'a, ()>;
}
