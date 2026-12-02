//! 每个 Turn 绑定同一组模型描述、工具路由和已验证实例租约。

use super::{
    super::{SchedulerSettings, model_observation::TextObservation, supervise},
    DispatchRuntime, load_pin, matches_binding, read_dispatch_binding,
};
use crate::{
    ServerState, VerifiedWorkerTextTool, WasiTextCatalog, WasiTextGateway, WorkerTextGateway,
    approval::renewal::Renewal,
    compose_fingerprints,
    memory_ranker::MemoryRanker,
    observability::component::ObservedProvider,
    service::{
        plugin_admin_runtime::PluginAdminRuntime,
        wasi_memory::combined_fingerprint,
        wasi_online::{WasiOnline, WasiSnapshot},
    },
    turn_runner::{TurnRunOutcome, TurnRunner, TurnRunnerError, reject_scheduled, selected_store},
    worker_memory::VerifiedWorkerMemory,
};
use codeagent_plugin_agent_runtime_v2::v1::agent_loop::{
    ApprovalCapability, Budget, CheckpointSealKey, KernelContext, KernelLimits,
    KernelModelProvider, KernelTextGateway, TextOperation, TextProviderIdentity, TextToolCall,
    TextToolOutcome,
};
use codeagent_plugin_agent_runtime_v2::v1::application::TurnSnapshot;
use codeagent_plugin_model_providers::LoopbackModelService;
use codeagent_plugin_session_management::storage::{ApprovalRenewalReceipt, LinkedApprovalState};
use core_contracts::{
    ApprovalId, CallContext, ErrorCategory, TurnDispatchRequest, TurnProviderBinding,
};
use std::{io, sync::Arc};
use tokio::{sync::watch, task::spawn_blocking};

#[cfg(test)]
#[path = "../../../tests/unit/scheduler/dispatch/online/tests.rs"]
mod tests;

pub(crate) struct OnlineDispatch<G> {
    pub(crate) base_provider: LoopbackModelService,
    pub(crate) base_gateway: G,
    pub(crate) base_fingerprint: Option<[u8; 32]>,
    pub(crate) worker: Option<PluginAdminRuntime>,
    pub(crate) wasi: Option<WasiOnline>,
    pub(crate) gated_operations: Vec<TextOperation>,
    pub(crate) checkpoint_key: Option<CheckpointSealKey>,
    pub(crate) memory_ranker: Option<MemoryRanker>,
    pub(crate) settings: SchedulerSettings,
}

impl<G: KernelTextGateway> OnlineDispatch<G> {
    pub(crate) fn admission_identity(&self) -> Option<TextProviderIdentity> {
        self.select(None, false)?
            .provider
            .approval_provider_identity()
    }

    pub(crate) async fn run(
        &self,
        state: ServerState,
        shutdown: watch::Receiver<bool>,
    ) -> io::Result<()> {
        supervise(
            state,
            self.settings,
            self.checkpoint_key.as_ref(),
            shutdown,
            self,
        )
        .await
    }

    fn snapshot(&self, worker: Option<WorkerSelection>, wasi: WasiSnapshot) -> DispatchSnapshot {
        let base = self
            .base_provider
            .clone()
            .with_text_tools(wasi.tools.operations().collect());
        let (worker, worker_memory) = match worker {
            Some(WorkerSelection::Tool(tool)) => (Some(tool), None),
            Some(WorkerSelection::Memory(memory)) => {
                (None, Some(MemoryRanker::Worker(Arc::new(memory))))
            }
            None => (None, None),
        };
        let memory = worker_memory
            .or_else(|| wasi.memory.map(MemoryRanker::Wasi))
            .or_else(|| self.memory_ranker.clone());
        DispatchSnapshot {
            provider: snapshot_provider(
                &base,
                worker
                    .as_ref()
                    .map(|worker| (worker.operation(), worker.fingerprint())),
                self.base_fingerprint,
                wasi.tools.fingerprint(),
                memory.as_ref().map(MemoryRanker::package_digest),
            ),
            worker,
            wasi_tools: wasi.tools,
            memory,
        }
    }

    fn routing_available(&self) -> bool {
        self.base_provider.is_active()
            && self
                .worker
                .as_ref()
                .is_none_or(PluginAdminRuntime::manager_available)
            && self.wasi.as_ref().is_none_or(WasiOnline::manager_available)
    }

    fn select(
        &self,
        pinned: Option<&TurnProviderBinding>,
        continuing_approval: bool,
    ) -> Option<DispatchSnapshot> {
        if !self.routing_available() {
            return None;
        }
        let (active, previous) = self
            .worker
            .as_ref()
            .map_or_else(Default::default, WorkerSelection::candidates);
        let selected = if let Some(pinned) = pinned {
            let wasm = self
                .wasi
                .as_ref()
                .map_or_else(|| vec![WasiSnapshot::default()], WasiOnline::candidates);
            select_pinned_snapshot([active, previous], wasm, pinned, |worker, wasi| {
                self.snapshot(worker, wasi)
            })
        } else {
            // 无绑定的旧审批只尝试无 Worker 的旧配置，签名检查点仍需校验。
            if continuing_approval {
                Some(self.snapshot(None, WasiSnapshot::default()))
            } else {
                let wasi = self
                    .wasi
                    .as_ref()
                    .map_or_else(WasiSnapshot::default, WasiOnline::active);
                Some(self.snapshot(active, wasi))
            }
        };
        self.routing_available().then_some(selected).flatten()
    }

    fn runner<'a, P: KernelModelProvider, T: KernelTextGateway>(
        &self,
        state: &ServerState,
        provider: &'a P,
        gateway: &'a T,
        observer: Option<&'a TextObservation>,
        memory: Option<MemoryRanker>,
    ) -> Result<TurnRunner<'a, P, T>, TurnRunnerError> {
        let mut runner = state.turn_runner(provider, gateway)?;
        if let Some(observer) = observer {
            runner = runner.with_model_observer(observer);
        }
        if let Some(key) = &self.checkpoint_key {
            runner = runner.with_checkpoint_key(key);
        }
        if self.settings.memory_retrieval_enabled {
            runner = runner.with_memory_retrieval();
            if let Some(ranker) = memory {
                runner = runner.with_memory_ranker(ranker);
            }
        }
        Ok(runner)
    }

    fn gateway(
        &self,
        worker: Option<VerifiedWorkerTextTool>,
        wasi_tools: WasiTextCatalog,
    ) -> WorkerTextGateway<WasiTextGateway<ToolFallback<'_, G>>> {
        WorkerTextGateway::new(
            WasiTextGateway::new(
                ToolFallback {
                    base: &self.base_gateway,
                    operations: &self.gated_operations,
                },
                wasi_tools,
            ),
            worker,
        )
    }
}

#[derive(Clone)]
enum WorkerSelection {
    Tool(VerifiedWorkerTextTool),
    Memory(VerifiedWorkerMemory),
}

impl WorkerSelection {
    fn candidates(runtime: &PluginAdminRuntime) -> (Option<Self>, Option<Self>) {
        if runtime.is_memory() {
            let (current, previous) = runtime.memory_candidates();
            (current.map(Self::Memory), previous.map(Self::Memory))
        } else {
            let (current, previous) = runtime.text_tool_candidates();
            (current.map(Self::Tool), previous.map(Self::Tool))
        }
    }
}

fn select_pinned_snapshot<W: Clone>(
    workers: [Option<W>; 2],
    wasm: Vec<WasiSnapshot>,
    pinned: &TurnProviderBinding,
    assemble: impl Fn(Option<W>, WasiSnapshot) -> DispatchSnapshot,
) -> Option<DispatchSnapshot> {
    // 完整配置指纹匹配后才选择快照，快照持有该版本的实例租约。
    wasm.into_iter().find_map(|wasi| {
        workers
            .iter()
            .flatten()
            .cloned()
            .map(Some)
            .chain([None])
            .map(|worker| assemble(worker, wasi.clone()))
            .find(|candidate| candidate.matches(pinned))
    })
}

fn snapshot_provider(
    base: &LoopbackModelService,
    worker: Option<(TextOperation, [u8; 32])>,
    static_tools: Option<[u8; 32]>,
    wasi_tools: Option<[u8; 32]>,
    memory: Option<[u8; 32]>,
) -> LoopbackModelService {
    let mut provider = base.clone();
    if let Some((operation, _)) = worker {
        provider = provider.with_text_tools(vec![operation]);
    }
    let tool = compose_fingerprints(
        wasi_tools,
        compose_fingerprints(static_tools, worker.map(|(_, digest)| digest)),
    );
    provider.with_dispatch_fingerprint(combined_fingerprint(tool, memory))
}

impl<G: KernelTextGateway> DispatchRuntime for OnlineDispatch<G> {
    async fn execute(
        &self,
        state: &ServerState,
        turn: &TurnSnapshot,
        context: KernelContext,
        approval: Option<LinkedApprovalState>,
        shutdown: watch::Receiver<bool>,
    ) -> Result<Option<TurnRunOutcome>, TurnRunnerError> {
        let store = state.storage.as_ref().ok_or(TurnRunnerError::NoStorage)?;
        let snapshot = if approval.is_some_and(|outcome| outcome != LinkedApprovalState::Approved) {
            // 否决或撤销只关闭等待状态，不调模型或工具，无须已停用版本。
            self.snapshot(None, WasiSnapshot::default())
        } else {
            let pinned = load_pin(state, turn).await?;
            match self.select(pinned.as_ref(), approval.is_some()) {
                Some(snapshot) => snapshot,
                // 管理器或 Provider 退役时保留原队列版本，等待可用执行入口。
                None if !self.routing_available() => {
                    return Err(TurnRunnerError::KernelUnavailable);
                }
                None if approval.is_none() => {
                    return reject_scheduled(
                        state,
                        turn,
                        &context,
                        shutdown,
                        ErrorCategory::Conflict,
                    )
                    .await;
                }
                None => return Err(TurnRunnerError::PinnedRouteUnavailable),
            }
        };
        let gateway = self.gateway(snapshot.worker, snapshot.wasi_tools);
        let observer = snapshot
            .provider
            .text_provider_identity()
            .map(|identity| TextObservation::new(store.clone(), identity));
        let provider = ObservedProvider(&snapshot.provider);
        self.runner(
            state,
            &provider,
            &gateway,
            observer.as_ref(),
            snapshot.memory,
        )?
        .execute(state, turn, context, approval, shutdown)
        .await
    }

    async fn renew(
        &self,
        state: &ServerState,
        command: Renewal,
        limits: KernelLimits,
        shutdown: watch::Receiver<bool>,
    ) -> Result<ApprovalRenewalReceipt, TurnRunnerError> {
        let owner = state.clone();
        let (command, binding) = spawn_blocking(move || {
            let request = command.as_record();
            let approval = selected_store(&owner)?;
            if let Some(receipt) = approval
                .replay_renewal(&request)
                .map_err(TurnRunnerError::CheckpointStorage)?
            {
                return Ok::<_, TurnRunnerError>((command, RenewalBinding::Replay(receipt)));
            }
            let checkpoint = approval
                .renewable_checkpoint(&request)
                .map_err(TurnRunnerError::CheckpointStorage)?
                .ok_or(TurnRunnerError::NotActive)?;
            let pinned = read_dispatch_binding(
                &owner,
                TurnDispatchRequest {
                    turn_id: &checkpoint.turn_id,
                    session_id: &checkpoint.session_id,
                    expected_state_version: request.suspended_version,
                },
            )?;
            Ok((command, RenewalBinding::Fresh(pinned)))
        })
        .await
        .map_err(TurnRunnerError::Background)??;
        let pinned = match binding {
            RenewalBinding::Replay(receipt) => return Ok(receipt),
            RenewalBinding::Fresh(pinned) => pinned,
        };
        let snapshot = self
            .select(pinned.as_ref(), true)
            .ok_or(TurnRunnerError::PinnedRouteUnavailable)?;
        let gateway = self.gateway(snapshot.worker, snapshot.wasi_tools);
        self.runner(state, &snapshot.provider, &gateway, None, snapshot.memory)?
            .renew(state, command, limits, shutdown)
            .await
    }
}

enum RenewalBinding {
    Replay(ApprovalRenewalReceipt),
    Fresh(Option<TurnProviderBinding>),
}

struct DispatchSnapshot {
    provider: LoopbackModelService,
    worker: Option<VerifiedWorkerTextTool>,
    wasi_tools: WasiTextCatalog,
    memory: Option<MemoryRanker>,
}

impl DispatchSnapshot {
    fn matches(&self, pin: &TurnProviderBinding) -> bool {
        matches_binding(&self.provider, pin)
    }
}

struct ToolFallback<'a, G> {
    base: &'a G,
    operations: &'a [TextOperation],
}

impl<G: KernelTextGateway> KernelTextGateway for ToolFallback<'_, G> {
    fn approval_capability(
        &self,
        call: &TextToolCall,
        context: &CallContext,
    ) -> Option<ApprovalCapability> {
        (!self.operations.contains(&call.operation))
            .then(|| self.base.approval_capability(call, context))
            .flatten()
    }

    async fn invoke(
        &self,
        call: &TextToolCall,
        approval: Option<&ApprovalId>,
        context: CallContext,
    ) -> Result<TextToolOutcome, ErrorCategory> {
        if self.operations.contains(&call.operation) {
            return Ok(TextToolOutcome::Denied);
        }
        self.base.invoke(call, approval, context).await
    }

    async fn invoke_for_turn(
        &self,
        call: &TextToolCall,
        approval: Option<&ApprovalId>,
        context: CallContext,
        version: i64,
        budget: Budget,
    ) -> Result<TextToolOutcome, ErrorCategory> {
        if self.operations.contains(&call.operation) {
            // 显式停用的操作也不能落到其他静态提供者。
            return Ok(TextToolOutcome::Denied);
        }
        self.base
            .invoke_for_turn(call, approval, context, version, budget)
            .await
    }
}
