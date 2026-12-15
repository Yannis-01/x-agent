//! AgentKernel 执行服务：实现 LoopFactory 与 AgentRuntime 契约。
//!
//! 四必需端口经构造注入；ContextAssembler/LoopSpawner 缺省内置。
//! 宿主控制方法只提出控制意图（取消/插队/转向），由唯一 LoopDriver 在事实
//! 边界收束；旧 fence 写入由 RunStore 拒绝。

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use agent_core_spec::agent_kernel::{
    AdmitRun, ContextAssembler, EventSink, ModelPort, ResumeRun, RunLease, RunStore, ToolPort,
};
use agent_core_spec::agent_kernel::{
    AgentRuntime, CancelRunRequest, CloseRunRequest, ControlAccepted, LoopFactory, RecoveryBatch,
    RecoveryScanRequest, ResumeRunRequest, RunHandle, RunSnapshot, RunState, RunSubscription,
    RuntimeSignal, StartRunRequest, SteerAccepted, SteerIntent, SteerRunRequest,
};
use agent_core_spec::agent_kernel::{
    CommitFacts, DurableFact, KernelError, KernelErrorCode, NewFact, OperationId, PublicationGap,
    Revision, RunBinding, RunId, RunTerminal, Timestamp,
};
use agent_core_spec::{CancellationToken, TurnId};
use futures_util::future::BoxFuture;
use futures_util::stream::BoxStream;
use tokio::sync::broadcast;

use super::context::DefaultContextAssembler;
use super::driver::LoopDriver;
use super::spawn::{LoopSpawner, ThreadSpawner};
use crate::digest;

/// 接纳请求摘要域。
const ADMIT_DOMAIN: &str = "agent_kernel.admit_request.v1";
/// 接管请求摘要域。
const RESUME_DOMAIN: &str = "agent_kernel.resume_request.v1";
/// 控制提交摘要域。
const CONTROL_DOMAIN: &str = "agent_kernel.control_request.v1";
/// 存储请求 DTO（AdmitRun/ResumeRun/CommitFacts）自带的 schema_version；
/// 请求摘要信封使用同一值（候选 1，待契约冻结）。
const REQUEST_SCHEMA_VERSION: u32 = 1;

/// 由操作标识确定性派生 run_id（幂等接纳/转向复用同一 run_id）。
pub fn run_id_for(operation_id: &OperationId) -> RunId {
    let hex = digest::sha256_hex(operation_id.as_str().as_bytes());
    let short: String = hex.chars().take(16).collect();
    RunId::new(format!("run-{short}"))
}

/// 当前 UTC 时间戳（候选 RFC 3339 毫秒约定）。
fn now_timestamp() -> Timestamp {
    Timestamp(chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
}

/// 一个待处理的转向命令。
#[derive(Clone, Debug)]
pub(crate) struct SteerCommand {
    pub intent: SteerIntent,
    pub input: String,
    pub confirmed_input: Option<agent_core_spec::agent_kernel::ConfirmedInputRef>,
    pub operation_id: OperationId,
}

/// 一个 Run 的内核控制块（易失，不充当恢复证据）。
struct RunControl {
    turn_id: TurnId,
    lease: RunLease,
    cancel: CancellationToken,
    active: Arc<AtomicBool>,
}

/// 一个 Turn 的当前 Run 与转向队列。
#[derive(Default)]
struct TurnControl {
    current_run: Option<RunId>,
    steer: VecDeque<SteerCommand>,
}

/// 构造 AgentKernel 所需的端口集合。
pub struct KernelPorts {
    /// 必需模型端口。
    pub model: Arc<dyn ModelPort>,
    /// 必需工具端口。
    pub tools: Arc<dyn ToolPort>,
    /// 必需事实存储端口。
    pub store: Arc<dyn RunStore>,
    /// 可选装配器；缺省使用默认装配。
    pub assembler: Option<Arc<dyn ContextAssembler>>,
    /// Required committed-fact, preview and request-audit sink.
    pub events: Arc<dyn EventSink>,
    /// 可选任务派发接缝；缺省使用独立线程派发。
    pub spawner: Option<Arc<dyn LoopSpawner>>,
    /// Optional framework-independent execution extensions.
    pub hooks: Option<Arc<dyn super::LoopHooks>>,
}

impl KernelPorts {
    /// 仅四必需端口；可选接缝使用内核缺省。
    pub fn required(
        model: Arc<dyn ModelPort>,
        tools: Arc<dyn ToolPort>,
        store: Arc<dyn RunStore>,
        events: Arc<dyn EventSink>,
    ) -> Self {
        Self {
            model,
            tools,
            store,
            events,
            assembler: None,
            spawner: None,
            hooks: None,
        }
    }
}

/// AgentKernel 唯一 Loop 执行服务。
pub struct AgentKernel {
    pub(crate) model: Arc<dyn ModelPort>,
    pub(crate) tools: Arc<dyn ToolPort>,
    pub(crate) store: Arc<dyn RunStore>,
    pub(crate) assembler: Arc<dyn ContextAssembler>,
    pub(crate) events: Arc<dyn EventSink>,
    spawner: Arc<dyn LoopSpawner>,
    pub(crate) hooks: Arc<dyn super::LoopHooks>,
    runs: Mutex<HashMap<RunId, RunControl>>,
    turns: Mutex<HashMap<TurnId, TurnControl>>,
    signals: broadcast::Sender<RuntimeSignal>,
    gaps: Mutex<Vec<PublicationGap>>,
    closed: AtomicBool,
    self_weak: Mutex<std::sync::Weak<AgentKernel>>,
}

impl AgentKernel {
    /// 以端口集合构造内核；可选接缝缺省内置。
    pub fn new(ports: impl Into<KernelPorts>) -> Arc<Self> {
        let ports = ports.into();
        let assembler = ports
            .assembler
            .unwrap_or_else(|| Arc::new(DefaultContextAssembler::new(ports.store.clone())));
        let events = ports.events;
        let spawner = ports.spawner.unwrap_or_else(|| Arc::new(ThreadSpawner));
        let hooks = ports
            .hooks
            .unwrap_or_else(|| Arc::new(super::NoopLoopHooks));
        let (signals, _) = broadcast::channel(256);
        let kernel = Arc::new(Self {
            model: ports.model,
            tools: ports.tools,
            store: ports.store,
            assembler,
            events,
            spawner,
            hooks,
            runs: Mutex::new(HashMap::new()),
            turns: Mutex::new(HashMap::new()),
            signals,
            gaps: Mutex::new(Vec::new()),
            closed: AtomicBool::new(false),
            self_weak: Mutex::new(std::sync::Weak::new()),
        });
        if let Ok(mut weak) = kernel.self_weak.lock() {
            *weak = Arc::downgrade(&kernel);
        }
        kernel
    }

    fn lock_runs(
        &self,
    ) -> Result<std::sync::MutexGuard<'_, HashMap<RunId, RunControl>>, KernelError> {
        self.runs.lock().map_err(|_| {
            KernelError::new(KernelErrorCode::Internal, "run registry lock is poisoned")
        })
    }

    fn lock_turns(
        &self,
    ) -> Result<std::sync::MutexGuard<'_, HashMap<TurnId, TurnControl>>, KernelError> {
        self.turns.lock().map_err(|_| {
            KernelError::new(KernelErrorCode::Internal, "turn registry lock is poisoned")
        })
    }

    pub(crate) fn emit(&self, signal: RuntimeSignal) {
        let _ = self.signals.send(signal);
    }

    pub(crate) fn record_gap(&self, gap: PublicationGap) {
        if let Ok(mut gaps) = self.gaps.lock() {
            gaps.push(gap);
        }
    }

    pub(crate) fn mark_parked(&self, _run_id: &RunId) {
        // 停泊标记仅用于观测；驱动退出时由 mark_inactive 复位 active。
    }

    pub(crate) fn mark_inactive(
        &self,
        run_id: &RunId,
        fence: agent_core_spec::agent_kernel::FencingToken,
    ) {
        if let Ok(runs) = self.runs.lock()
            && let Some(control) = runs.get(run_id)
            && control.lease.fencing_token == fence
        {
            control.active.store(false, Ordering::SeqCst);
        }
    }

    pub(crate) fn peek_steer(&self, turn_id: &TurnId) -> Option<SteerCommand> {
        self.turns.lock().ok()?.get(turn_id)?.steer.front().cloned()
    }

    pub(crate) fn take_steer(&self, turn_id: &TurnId) -> Option<SteerCommand> {
        self.turns.lock().ok()?.get_mut(turn_id)?.steer.pop_front()
    }

    fn enqueue_steer(&self, turn_id: &TurnId, command: SteerCommand) -> Result<(), KernelError> {
        self.lock_turns()?
            .entry(turn_id.clone())
            .or_default()
            .steer
            .push_back(command);
        Ok(())
    }

    /// 当前 Turn 的修订（用于接纳后继 Run）。
    async fn turn_revision(&self, turn_id: &TurnId) -> Result<Option<u64>, KernelError> {
        let current = self
            .lock_turns()?
            .get(turn_id)
            .and_then(|t| t.current_run.clone());
        match current {
            Some(run_id) => {
                let snapshot = self
                    .store
                    .load(agent_core_spec::agent_kernel::LoadRun {
                        turn_id: turn_id.clone(),
                        run_id,
                    })
                    .await?;
                Ok(Some(snapshot.revision))
            }
            None => Ok(None),
        }
    }

    fn register(&self, lease: RunLease) -> Result<bool, KernelError> {
        let run_id = lease.handle.run_id.clone();
        let turn_id = lease.handle.turn_id.clone();
        let mut runs = self.lock_runs()?;
        if let Some(current) = runs.get(&run_id) {
            if current.turn_id != turn_id {
                return Err(KernelError::new(
                    KernelErrorCode::IdempotencyConflict,
                    "run identity belongs to another Turn",
                ));
            }
            // A replay is a receipt query, never another scheduling grant.
            // Keep the original active flag and never reinstall an older fence.
            if current.lease.fencing_token >= lease.fencing_token {
                return Ok(false);
            }
        }
        runs.insert(
            run_id.clone(),
            RunControl {
                turn_id: turn_id.clone(),
                lease,
                cancel: CancellationToken::new(),
                active: Arc::new(AtomicBool::new(false)),
            },
        );
        let mut turns = self.lock_turns()?;
        let entry = turns.entry(turn_id).or_default();
        entry.current_run = Some(run_id);
        Ok(true)
    }

    fn spawn_driver(self: &Arc<Self>, lease: RunLease, input: String) -> Result<(), KernelError> {
        let run_id = lease.handle.run_id.clone();
        let (cancel, active) = {
            let runs = self.lock_runs()?;
            let control = runs.get(&run_id).ok_or_else(|| {
                KernelError::new(KernelErrorCode::RunNotFound, "run control disappeared")
            })?;
            if control.lease.fencing_token != lease.fencing_token {
                return Err(KernelError::new(
                    KernelErrorCode::StaleRun,
                    "driver fence was replaced before scheduling",
                ));
            }
            (control.cancel.clone(), control.active.clone())
        };
        if active
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Ok(());
        }
        let driver = LoopDriver::new(self.clone(), lease, input, cancel)?;
        let result = self.spawner.spawn(Box::pin(async move {
            driver.run().await;
        }));
        if result.is_err() {
            active.store(false, Ordering::SeqCst);
        }
        result
    }

    /// 接纳一个后继 Run（转向/插队/逻辑重试），复用固定绑定。
    pub(crate) async fn admit_successor(
        self: &Arc<Self>,
        turn_id: &TurnId,
        binding: &RunBinding,
        command: SteerCommand,
    ) -> Result<RunHandle, KernelError> {
        let run_id = run_id_for(&command.operation_id);
        if let Some(control) = self.lock_runs()?.get(&run_id) {
            return Ok(control.lease.handle.clone());
        }
        // 后继接纳使用与转向控制提交不同的 operation_id（共享 Turn 操作命名空间）。
        let admit_op = OperationId::new(format!(
            "admit-{}",
            digest::sha256_hex(command.operation_id.as_str().as_bytes())
                .chars()
                .take(16)
                .collect::<String>()
        ));
        let revision = self.turn_revision(turn_id).await?.ok_or_else(|| {
            KernelError::new(
                KernelErrorCode::Internal,
                "successor turn revision is unknown",
            )
        })?;
        let mut payload = serde_json::json!({
                "turn_id": turn_id,
                "run_id": run_id,
                "operation_id": admit_op,
                "input": command.input,
                "binding": binding,
        });
        if let Some(input) = &command.confirmed_input {
            payload["confirmed_input"] = serde_json::json!(input);
        }
        let request_digest = digest::domain_digest(ADMIT_DOMAIN, REQUEST_SCHEMA_VERSION, &payload)?;
        let lease = self
            .store
            .admit(AdmitRun {
                confirmed_input: command.confirmed_input,
                schema_version: 1,
                turn_id: turn_id.clone(),
                run_id: run_id.clone(),
                operation_id: admit_op.clone(),
                expected_revision: Some(Revision(revision)),
                binding: binding.clone(),
                input: command.input.clone(),
                request_digest,
                initial_facts: Vec::new(),
            })
            .await?;
        let handle = lease.handle.clone();
        if !lease.admission_replayed && self.register(lease.clone())? {
            self.spawn_driver(lease, command.input)?;
        }
        Ok(handle)
    }

    /// 查找一个 Run 所属 Turn（注册表或恢复扫描）。
    async fn find_turn(&self, run_id: &RunId) -> Result<TurnId, KernelError> {
        if let Some(control) = self.lock_runs()?.get(run_id) {
            return Ok(control.turn_id.clone());
        }
        let mut after = None;
        loop {
            let batch = self
                .store
                .scan_recovery(agent_core_spec::agent_kernel::RecoveryScan {
                    after: after.clone(),
                    limit: 256,
                })
                .await?;
            if let Some(handle) = batch.runs.iter().find(|handle| &handle.run_id == run_id) {
                return Ok(handle.turn_id.clone());
            }
            match batch.next {
                Some(next) => after = Some(next),
                None => {
                    return Err(KernelError::new(
                        KernelErrorCode::RunNotFound,
                        "run is absent from the recovery scan",
                    ));
                }
            }
        }
    }

    /// 控制事实提交（取消/转向）：同 operation_id 有界重试。
    async fn commit_control(
        &self,
        lease: &RunLease,
        payloads: Vec<DurableFact>,
        operation_id: OperationId,
    ) -> Result<(), KernelError> {
        let binding_digest = digest::run_binding_digest(&lease.binding)?;
        let mut facts = Vec::new();
        for (index, payload) in payloads.iter().enumerate() {
            facts.push(NewFact {
                fact_id: agent_core_spec::agent_kernel::FactId::new(format!(
                    "fc-{}-{}-{}",
                    lease.handle.run_id.as_str(),
                    lease.fencing_token.0,
                    index
                )),
                kind: payload.kind(),
                payload_digest: digest::fact_payload_digest(payload)?,
                payload: payload.clone(),
                occurred_at: now_timestamp(),
            });
        }
        let request_digest = digest::domain_digest(
            CONTROL_DOMAIN,
            REQUEST_SCHEMA_VERSION,
            &serde_json::json!({
                "turn_id": lease.handle.turn_id,
                "run_id": lease.handle.run_id,
                "operation_id": operation_id,
                "facts": facts,
            }),
        )?;
        for _ in 0..64 {
            let snapshot = self
                .store
                .load(agent_core_spec::agent_kernel::LoadRun {
                    turn_id: lease.handle.turn_id.clone(),
                    run_id: lease.handle.run_id.clone(),
                })
                .await?;
            let request = CommitFacts {
                schema_version: 1,
                turn_id: lease.handle.turn_id.clone(),
                run_id: lease.handle.run_id.clone(),
                expected_revision: Revision(snapshot.revision),
                fencing_token: lease.fencing_token,
                binding_digest: binding_digest.clone(),
                operation_id: operation_id.clone(),
                request_digest: request_digest.clone(),
                facts: facts.clone(),
            };
            match self.store.commit(request).await {
                Ok(_) => return Ok(()),
                Err(error) if error.code == KernelErrorCode::RevisionConflict => continue,
                Err(error) => return Err(error),
            }
        }
        Err(KernelError::new(
            KernelErrorCode::Internal,
            "control commit retry budget exhausted",
        ))
    }
}

impl LoopFactory for AgentKernel {
    fn start<'a>(
        &'a self,
        request: StartRunRequest,
    ) -> BoxFuture<'a, Result<RunHandle, KernelError>> {
        Box::pin(async move {
            if self.closed.load(Ordering::SeqCst) {
                return Err(KernelError::new(
                    KernelErrorCode::NotReady,
                    "kernel is closed",
                ));
            }
            if request.schema_version != 1 {
                return Err(KernelError::new(
                    KernelErrorCode::SchemaUnsupported,
                    "only schema version 1 is supported",
                ));
            }
            agent_core_spec::agent_kernel::validate_kernel_id(request.turn_id.as_str())?;
            agent_core_spec::agent_kernel::validate_kernel_id(request.operation_id.as_str())?;
            request.binding.validate()?;
            if let Some(input) = &request.confirmed_input {
                input.validate()?;
                if input.operation_id != request.operation_id {
                    return Err(KernelError::new(
                        KernelErrorCode::InvalidInput,
                        "confirmed input belongs to another admission operation",
                    ));
                }
            }
            let run_id = run_id_for(&request.operation_id);
            if let Some(control) = self.lock_runs()?.get(&run_id)
                && control.turn_id != request.turn_id
            {
                return Err(KernelError::new(
                    KernelErrorCode::IdempotencyConflict,
                    "operation belongs to another Turn",
                ));
            }
            let expected = self.turn_revision(&request.turn_id).await?;
            let mut payload = serde_json::json!({
                "turn_id": request.turn_id,
                "run_id": run_id,
                "operation_id": request.operation_id,
                "input": request.input,
                "binding": request.binding,
            });
            if let (Some(input), Some(fields)) = (&request.confirmed_input, payload.as_object_mut())
            {
                fields.insert("confirmed_input".to_owned(), serde_json::json!(input));
            }
            let request_digest =
                digest::domain_digest(ADMIT_DOMAIN, REQUEST_SCHEMA_VERSION, &payload)?;
            let lease = self
                .store
                .admit(AdmitRun {
                    confirmed_input: request.confirmed_input,
                    schema_version: 1,
                    turn_id: request.turn_id.clone(),
                    run_id: run_id.clone(),
                    operation_id: request.operation_id.clone(),
                    expected_revision: expected.map(Revision),
                    binding: request.binding.clone(),
                    input: request.input.clone(),
                    request_digest,
                    initial_facts: Vec::new(),
                })
                .await?;
            let handle = lease.handle.clone();
            if !lease.admission_replayed && self.register(lease.clone())? {
                // Scheduling happens only after durable semantic replay validation.
                let kernel = self.arc_self()?;
                kernel.spawn_driver(lease, request.input)?;
            }
            Ok(handle)
        })
    }

    fn resume<'a>(
        &'a self,
        request: ResumeRunRequest,
    ) -> BoxFuture<'a, Result<RunHandle, KernelError>> {
        Box::pin(async move {
            if request.schema_version != 1 {
                return Err(KernelError::new(
                    KernelErrorCode::SchemaUnsupported,
                    "only schema version 1 is supported",
                ));
            }
            let turn_id = self.find_turn(&request.run_id).await?;
            let snapshot = self
                .store
                .load(agent_core_spec::agent_kernel::LoadRun {
                    turn_id: turn_id.clone(),
                    run_id: request.run_id.clone(),
                })
                .await?;
            if matches!(snapshot.state, RunState::Terminated(_)) {
                return Ok(snapshot.handle);
            }
            let binding_digest = digest::run_binding_digest(&snapshot.binding)?;
            let request_digest = digest::domain_digest(
                RESUME_DOMAIN,
                REQUEST_SCHEMA_VERSION,
                &serde_json::json!({
                    "turn_id": turn_id,
                    "run_id": request.run_id,
                    "operation_id": request.operation_id,
                    "expected_revision": request.expected_revision,
                }),
            )?;
            let lease = self
                .store
                .resume(ResumeRun {
                    schema_version: 1,
                    turn_id: turn_id.clone(),
                    run_id: request.run_id.clone(),
                    operation_id: request.operation_id.clone(),
                    expected_revision: Revision(request.expected_revision),
                    binding_digest,
                    subject_digest: snapshot.binding.subject_digest.clone(),
                    request_digest,
                })
                .await?;
            let handle = lease.handle.clone();
            // 输入从 RunStore 已提交事实读回，不用易失注册表（M2）。
            let input = super::view::read_view(self.store.as_ref(), &turn_id, &request.run_id)
                .await?
                .admitted_input
                .unwrap_or_default();
            if self.register(lease.clone())? {
                let kernel = self.arc_self()?;
                kernel.spawn_driver(lease, input)?;
            }
            Ok(handle)
        })
    }

    fn recover<'a>(
        &'a self,
        request: RecoveryScanRequest,
    ) -> BoxFuture<'a, Result<RecoveryBatch, KernelError>> {
        Box::pin(async move {
            self.store
                .scan_recovery(agent_core_spec::agent_kernel::RecoveryScan {
                    after: request.after,
                    limit: request.limit,
                })
                .await
        })
    }
}

impl AgentKernel {
    /// 取得自身 Arc（start/resume 以 &self 调用，派发需要 'static Arc）。
    fn arc_self(&self) -> Result<Arc<Self>, KernelError> {
        // 通过注册表中保存的弱引用取得自身 Arc。
        let weak = self.self_weak.lock().map_err(|_| {
            KernelError::new(KernelErrorCode::Internal, "self reference lock is poisoned")
        })?;
        weak.upgrade().ok_or_else(|| {
            KernelError::new(
                KernelErrorCode::Internal,
                "kernel self reference is unavailable",
            )
        })
    }
}

impl AgentRuntime for AgentKernel {
    fn snapshot<'a>(&'a self, run_id: RunId) -> BoxFuture<'a, Result<RunSnapshot, KernelError>> {
        Box::pin(async move {
            let turn_id = self.find_turn(&run_id).await?;
            self.store
                .load(agent_core_spec::agent_kernel::LoadRun { turn_id, run_id })
                .await
        })
    }

    fn cancel<'a>(
        &'a self,
        request: CancelRunRequest,
    ) -> BoxFuture<'a, Result<ControlAccepted, KernelError>> {
        Box::pin(async move {
            let (turn_id, lease, cancel) = {
                let runs = self.lock_runs()?;
                let control = runs.get(&request.run_id).ok_or_else(|| {
                    KernelError::new(KernelErrorCode::RunNotFound, "run is not registered")
                })?;
                (
                    control.turn_id.clone(),
                    control.lease.clone(),
                    control.cancel.clone(),
                )
            };
            cancel.cancel();
            let snapshot = self
                .store
                .load(agent_core_spec::agent_kernel::LoadRun {
                    turn_id: turn_id.clone(),
                    run_id: request.run_id.clone(),
                })
                .await?;
            if !matches!(snapshot.state, RunState::Terminated(_)) {
                let _ = self
                    .commit_control(
                        &lease,
                        vec![DurableFact::CancelRequested {
                            operation_id: request.operation_id.clone(),
                            reason: request.reason.clone(),
                        }],
                        request.operation_id.clone(),
                    )
                    .await;
            }
            Ok(ControlAccepted {
                operation_id: request.operation_id,
                accepted_revision: snapshot.revision,
            })
        })
    }

    fn steer<'a>(
        &'a self,
        request: SteerRunRequest,
    ) -> BoxFuture<'a, Result<SteerAccepted, KernelError>> {
        Box::pin(async move {
            if let Some(input) = &request.confirmed_input {
                input.validate()?;
                if input.operation_id != request.operation_id {
                    return Err(KernelError::new(
                        KernelErrorCode::InvalidInput,
                        "confirmed input belongs to another steering operation",
                    ));
                }
            }
            let current = self
                .lock_turns()?
                .get(&request.turn_id)
                .and_then(|turn| turn.current_run.clone())
                .ok_or_else(|| {
                    KernelError::new(KernelErrorCode::RunNotFound, "turn has no current run")
                })?;
            let (lease, cancel, active) = {
                let runs = self.lock_runs()?;
                let control = runs.get(&current).ok_or_else(|| {
                    KernelError::new(KernelErrorCode::RunNotFound, "run is not registered")
                })?;
                (
                    control.lease.clone(),
                    control.cancel.clone(),
                    control.active.clone(),
                )
            };
            let snapshot = self
                .store
                .load(agent_core_spec::agent_kernel::LoadRun {
                    turn_id: request.turn_id.clone(),
                    run_id: current.clone(),
                })
                .await?;
            let terminated = matches!(snapshot.state, RunState::Terminated(_));
            let command = SteerCommand {
                confirmed_input: request.confirmed_input,
                intent: request.intent,
                input: request.input.clone(),
                operation_id: request.operation_id.clone(),
            };
            let mut resulting_run = None;
            match request.intent {
                SteerIntent::Redirect => {
                    cancel.cancel();
                    if !active.load(Ordering::SeqCst) {
                        if !terminated {
                            let successor = run_id_for(&request.operation_id);
                            self.commit_control(
                                &lease,
                                vec![
                                    DurableFact::RunSuperseded {
                                        successor_run_id: successor,
                                    },
                                    DurableFact::RunTerminal {
                                        terminal: RunTerminal::Cancelled,
                                    },
                                ],
                                request.operation_id.clone(),
                            )
                            .await?;
                        }
                        let kernel = self.arc_self()?;
                        resulting_run = Some(
                            kernel
                                .admit_successor(&request.turn_id, &snapshot.binding, command)
                                .await?,
                        );
                    } else {
                        self.enqueue_steer(&request.turn_id, command)?;
                    }
                }
                SteerIntent::Interject | SteerIntent::AfterTurn => {
                    if terminated {
                        let kernel = self.arc_self()?;
                        resulting_run = Some(
                            kernel
                                .admit_successor(&request.turn_id, &snapshot.binding, command)
                                .await?,
                        );
                    } else {
                        self.enqueue_steer(&request.turn_id, command)?;
                    }
                }
            }
            let revision = self
                .store
                .load(agent_core_spec::agent_kernel::LoadRun {
                    turn_id: request.turn_id.clone(),
                    run_id: current,
                })
                .await?
                .revision;
            Ok(SteerAccepted {
                operation_id: request.operation_id,
                turn_id: request.turn_id,
                accepted_revision: revision,
                resulting_run,
            })
        })
    }

    fn subscribe<'a>(
        &'a self,
        request: RunSubscription,
    ) -> BoxStream<'a, Result<RuntimeSignal, KernelError>> {
        let receiver = self.signals.subscribe();
        let filter = request.run_id;
        Box::pin(futures_util::stream::unfold(
            receiver,
            move |mut receiver| {
                let filter = filter.clone();
                async move {
                    loop {
                        match receiver.recv().await {
                            Ok(signal) => {
                                let matches = match &filter {
                                    None => true,
                                    Some(run_id) => signal_run_id(&signal).as_ref() == Some(run_id),
                                };
                                if matches {
                                    return Some((Ok(signal), receiver));
                                }
                            }
                            Err(broadcast::error::RecvError::Lagged(_)) => continue,
                            Err(broadcast::error::RecvError::Closed) => return None,
                        }
                    }
                }
            },
        ))
    }

    fn close<'a>(
        &'a self,
        request: CloseRunRequest,
    ) -> BoxFuture<'a, Result<ControlAccepted, KernelError>> {
        Box::pin(async move {
            let control = self.lock_runs()?.remove(&request.run_id).ok_or_else(|| {
                KernelError::new(KernelErrorCode::RunNotFound, "run is not registered")
            })?;
            control.cancel.cancel();
            let snapshot = self
                .store
                .load(agent_core_spec::agent_kernel::LoadRun {
                    turn_id: control.turn_id,
                    run_id: request.run_id,
                })
                .await?;
            Ok(ControlAccepted {
                operation_id: request.operation_id,
                accepted_revision: snapshot.revision,
            })
        })
    }
}

fn signal_run_id(signal: &RuntimeSignal) -> Option<RunId> {
    match signal {
        RuntimeSignal::Snapshot(snapshot) | RuntimeSignal::Terminal(snapshot) => {
            Some(snapshot.handle.run_id.clone())
        }
        RuntimeSignal::Delta(delta) => Some(delta.run_id.clone()),
    }
}

/// 共享内核句柄：本地新类型，便于服务包装持有 `Arc<AgentKernel>` 并实现契约。
#[derive(Clone)]
pub struct KernelHandle(pub Arc<AgentKernel>);

impl LoopFactory for KernelHandle {
    fn start<'a>(
        &'a self,
        request: StartRunRequest,
    ) -> BoxFuture<'a, Result<RunHandle, KernelError>> {
        self.0.start(request)
    }
    fn resume<'a>(
        &'a self,
        request: ResumeRunRequest,
    ) -> BoxFuture<'a, Result<RunHandle, KernelError>> {
        self.0.resume(request)
    }
    fn recover<'a>(
        &'a self,
        request: RecoveryScanRequest,
    ) -> BoxFuture<'a, Result<RecoveryBatch, KernelError>> {
        self.0.recover(request)
    }
}

impl AgentRuntime for KernelHandle {
    fn snapshot<'a>(&'a self, run_id: RunId) -> BoxFuture<'a, Result<RunSnapshot, KernelError>> {
        self.0.snapshot(run_id)
    }
    fn cancel<'a>(
        &'a self,
        request: CancelRunRequest,
    ) -> BoxFuture<'a, Result<ControlAccepted, KernelError>> {
        self.0.cancel(request)
    }
    fn steer<'a>(
        &'a self,
        request: SteerRunRequest,
    ) -> BoxFuture<'a, Result<SteerAccepted, KernelError>> {
        self.0.steer(request)
    }
    fn subscribe<'a>(
        &'a self,
        request: RunSubscription,
    ) -> BoxStream<'a, Result<RuntimeSignal, KernelError>> {
        self.0.subscribe(request)
    }
    fn close<'a>(
        &'a self,
        request: CloseRunRequest,
    ) -> BoxFuture<'a, Result<ControlAccepted, KernelError>> {
        self.0.close(request)
    }
}
