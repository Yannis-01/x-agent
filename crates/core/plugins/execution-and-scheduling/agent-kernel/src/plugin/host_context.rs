//! In-memory host context registry shared by the kernel plugin and its host facade.

use std::collections::BTreeMap;
use std::sync::Mutex;

use cordis_plugin_sdk::Service;
use core_contracts::TurnId;
use core_contracts::agent_kernel::RunId;

use crate::r#loop::{LoopHostContext, LoopHostContexts};

/// Internal service used only by the trusted host assembly.
pub struct AgentKernelHostContextService {
    /// 共享的宿主上下文注册表（内核插件与宿主 facade 共用）。
    pub contexts: std::sync::Arc<HostContextRegistry>,
}

impl Service for AgentKernelHostContextService {
    const NAME: &'static str = "agent_kernel.host_context.v1";
}

/// Runtime-owned context registry; no durable facts or model input are stored here.
#[derive(Default)]
pub struct HostContextRegistry {
    by_turn: Mutex<BTreeMap<TurnId, LoopHostContext>>,
    by_run: Mutex<BTreeMap<RunId, LoopHostContext>>,
}

impl LoopHostContexts for HostContextRegistry {
    fn context_for(&self, turn_id: &TurnId, run_id: &RunId) -> Option<LoopHostContext> {
        self.by_run
            .lock()
            .ok()?
            .get(run_id)
            .cloned()
            .or_else(|| self.by_turn.lock().ok()?.get(turn_id).cloned())
    }

    fn register(&self, context: LoopHostContext, turn_id: TurnId) {
        if let Ok(mut contexts) = self.by_turn.lock() {
            contexts.insert(turn_id, context.clone());
        }
        if let Ok(mut contexts) = self.by_run.lock() {
            contexts.insert(context.run_id.clone(), context);
        }
    }

    fn remove(&self, run_id: &RunId) {
        if let Ok(mut contexts) = self.by_run.lock() {
            contexts.remove(run_id);
        }
    }
}
