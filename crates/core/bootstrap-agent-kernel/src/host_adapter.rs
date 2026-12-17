//! AgentKernel 宿主适配 facade（PR-7，adapters_and_migration.md 4.2/5/8.1）。
//!
//! 把 session-controller／headless 的公开语义（prompt／abort／status／resume）
//! 映射到 `agent_kernel` 的 LoopFactory／AgentRuntime 候选契约。本模块只做映射、
//! 身份登记与只读投影，不驱动公开执行：v2 仍是唯一权威，公开 HTTP／SSE 入口
//! 不经本 facade 接线（切流留待后续裁决）。
//!
//! 身份映射规则（contract_freeze.md 5.2、loop_and_state.md 5.6）：
//!
//! - 一次用户逻辑输入（v2 prompt 提交，类比旧 Query）建立一个目标 Turn；
//!   `turn_id = "turn-" + sha256(host.turn 域, {session_id, prompt_key})[..16]`。
//!   会话是长生命周期对象，一个会话登记多个有序 Turn；不把 session_id 直接
//!   复用为 turn_id，也不把 v2 内部 turn_id 提升为目标逻辑 Turn。
//! - `prompt_key` 优先取客户端显式身份（message_id）；缺省时按输入语义正文
//!   摘要派生 `auto-<sha256[..16]>`，保证同一逻辑输入重试得到同一操作身份。
//! - `operation_id = "op-" + sha256(host.prompt 域, {session_id, prompt_key})[..16]`；
//!   run_id 由内核按 operation_id 派生（run_id_for），宿主不复制该算法，
//!   只在接纳后登记 prompt↔run 链接。同键异文在登记层与内核接纳层都冲突。
//! - 所有链接以 LegacyIdentityLink 形式登记（legacy_kind／legacy_id／turn／run／
//!   mapping_reason），是内部追溯数据，不进入公开载荷。
//!
//! RunBinding 构造责任（adapters_and_migration.md 3.1/4.1）：主体、模型、工具目录、
//! 策略代次、权限边界与配置摘要在接纳前冻结。工具目录摘要来自 ToolPort 提供方的
//! 固定目录（FrozenCatalog），策略／权限边界摘要来自 Policy 提供方事实，
//! 由装配方经 [`HostBindingFacts`] 传入；facade 只冻结每次输入的模型与配置投影，
//! 不运行中改写已固定绑定。摘要域为候选域，待契约冻结后对齐。
//!
//! 摘要对齐 contract_freeze.md 3.3 行163 候选目标信封（candidate_pending_freeze，
//! 冻结需评审）：`{domain,schema_version,payload}` → RFC 8785 规范化 JSON →
//! SHA-256。宿主身份/主体/配置投影无 DTO schema_version 字段，信封统一用
//! 候选默认 `digest::CANDIDATE_SCHEMA_VERSION`（=1，文档标注，待冻结）。

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

use agent_runtime_contracts::agent_kernel::{
    AgentKernelLoopFactoryService, AgentKernelRunStoreService, AgentKernelRuntimeService,
    CancelRunRequest, HistoryQuery, LoadRun, ResumeRunRequest, RunHandle, RunSnapshot, RunState,
    StartRunRequest, SteerAccepted, SteerIntent, SteerRunRequest,
};
use agent_runtime_contracts::execution_and_scheduling::{
    LoopLimits, RunAgentRequest, VisibilityStatus,
};
use codeagent_plugin_agent_kernel::digest;
use context_management_contracts::session::{
    ConfirmedMessageError, ConversationMessage, Message, MessageBlock, MessageHead, MessageId,
    MessageWriteError, service::SessionService,
};
use core_contracts::agent_kernel::{
    ConfirmedInputRef, ConversationRevision, Digest, DurableFact, KernelError, KernelErrorCode,
    ModelBinding, ModelBlock, OperationId, RunBinding, RunId, RunLimits, SubjectRef,
};
use core_contracts::{SessionId, TurnId};
use serde::Serialize;

/// 会话→工作区解析器：按会话标识取宿主事件作用域绑定的 workspace。
pub type WorkspaceResolver = Arc<dyn Fn(&SessionId) -> Option<String> + Send + Sync>;

/// 宿主 Turn 身份派生域（候选，待契约冻结）。
pub const HOST_TURN_DOMAIN: &str = "agent_kernel.host.turn.v1";
/// 宿主 prompt 操作身份派生域（候选，待契约冻结）。
pub const HOST_PROMPT_DOMAIN: &str = "agent_kernel.host.prompt.v1";
/// 宿主控制操作身份派生域（候选，待契约冻结）。
pub const HOST_CONTROL_DOMAIN: &str = "agent_kernel.host.control.v1";
/// 主体摘要域（候选，待契约冻结）。
pub const HOST_SUBJECT_DOMAIN: &str = "agent_kernel.host.subject.v1";
/// 配置快照摘要域（候选，待契约冻结）。
pub const HOST_CONFIG_DOMAIN: &str = "agent_kernel.host.config.v1";

/// 宿主适配层的稳定错误：内核错误透传，身份与输入错误在本层分类。
#[derive(Debug)]
pub enum HostAdapterError {
    /// 内核契约返回的错误，原样保留稳定错误码。
    Kernel(KernelError),
    /// 请求输入不满足宿主映射前提。
    InvalidInput(String),
    /// 同一身份键登记了不同正文，按迁移冲突处理，不自动合并。
    IdentityConflict(String),
}

impl From<KernelError> for HostAdapterError {
    fn from(error: KernelError) -> Self {
        Self::Kernel(error)
    }
}

impl std::fmt::Display for HostAdapterError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Kernel(error) => write!(formatter, "{error}"),
            Self::InvalidInput(detail) => write!(formatter, "invalid host input: {detail}"),
            Self::IdentityConflict(detail) => write!(formatter, "identity conflict: {detail}"),
        }
    }
}

impl std::error::Error for HostAdapterError {}

/// 校验会话标识满足内核 ID 约束（非空、无首尾空白、无控制字符）。
fn validate_session(session_id: &SessionId) -> Result<(), HostAdapterError> {
    let value = session_id.as_str();
    if value.is_empty() || value.trim() != value {
        return Err(HostAdapterError::InvalidInput(
            "session id must be nonempty without leading or trailing whitespace".to_owned(),
        ));
    }
    core_contracts::agent_kernel::validate_kernel_id(value)?;
    Ok(())
}

/// 按稳定域从 (session_id, prompt_key) 派生一个内核合法标识。
fn derived_id(
    domain: &str,
    prefix: &str,
    session_id: &SessionId,
    prompt_key: &str,
) -> Result<String, HostAdapterError> {
    validate_session(session_id)?;
    if prompt_key.is_empty() || prompt_key.trim() != prompt_key {
        return Err(HostAdapterError::InvalidInput(
            "prompt key must be nonempty without leading or trailing whitespace".to_owned(),
        ));
    }
    let projection = serde_json::json!({
        "session_id": session_id.as_str(),
        "prompt_key": prompt_key,
    });
    // 宿主身份投影无 DTO schema_version：候选默认 1（待冻结）。
    let derived = digest::domain_digest(domain, digest::CANDIDATE_SCHEMA_VERSION, &projection)?;
    let short: String = derived.value.chars().take(16).collect();
    let value = format!("{prefix}-{short}");
    core_contracts::agent_kernel::validate_kernel_id(&value)?;
    Ok(value)
}

/// session↔Turn 映射：一次逻辑输入一个 Turn，确定性派生、永不复用。
pub fn turn_id_for(session_id: &SessionId, prompt_key: &str) -> Result<TurnId, HostAdapterError> {
    Ok(TurnId::new(derived_id(
        HOST_TURN_DOMAIN,
        "turn",
        session_id,
        prompt_key,
    )?))
}

/// prompt↔操作身份映射：同一逻辑输入重试复用同一 operation_id（幂等接纳）。
pub fn operation_id_for(
    session_id: &SessionId,
    prompt_key: &str,
) -> Result<OperationId, HostAdapterError> {
    Ok(OperationId::new(derived_id(
        HOST_PROMPT_DOMAIN,
        "op",
        session_id,
        prompt_key,
    )?))
}

/// 控制操作（abort／resume／steer／cutover-cancel）的确定性操作身份。
pub(super) fn control_operation_id(
    kind: &str,
    turn_id: &TurnId,
    key: &str,
) -> Result<OperationId, HostAdapterError> {
    let projection = serde_json::json!({
        "kind": kind,
        "turn_id": turn_id,
        "key": key,
    });
    // 宿主控制投影无 DTO schema_version：候选默认 1（待冻结）。
    let derived = digest::domain_digest(
        HOST_CONTROL_DOMAIN,
        digest::CANDIDATE_SCHEMA_VERSION,
        &projection,
    )?;
    let short: String = derived.value.chars().take(16).collect();
    let value = format!("{kind}-{short}");
    core_contracts::agent_kernel::validate_kernel_id(&value)?;
    Ok(OperationId::new(value))
}

/// 输入语义指纹：同键异文判定与缺省 prompt_key 派生的唯一正文来源。
pub fn prompt_fingerprint(request: &RunAgentRequest) -> Result<String, HostAdapterError> {
    let projection = serde_json::json!({
        "prompt": request.prompt,
        "agent_options": request.agent_options,
        "steer": request.steer,
        "limits": request.limits,
    });
    Ok(digest::canonical_json(&projection)?)
}

/// prompt 身份键：显式客户端身份优先，缺省按语义指纹派生。
pub fn prompt_key_for(request: &RunAgentRequest, message_id: Option<&str>) -> String {
    if let Some(id) = message_id.or(request.input_id.as_deref()) {
        let trimmed = id.trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }
    let fingerprint = prompt_fingerprint(request)
        .map(|text| digest::sha256_hex(text.as_bytes()))
        .unwrap_or_else(|_| digest::sha256_hex(request.prompt.text.as_bytes()));
    let short: String = fingerprint.chars().take(16).collect();
    format!("auto-{short}")
}

/// 一条旧身份到新事实的追溯链接（LegacyIdentityLink 的宿主登记形式）。
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct IdentityLink {
    /// 旧身份类别：v2_session／v2_prompt／v2_run／kernel_operation 等。
    pub legacy_kind: String,
    /// 旧身份值。
    pub legacy_id: String,
    /// 关联的目标 Turn。
    pub turn_id: Option<TurnId>,
    /// 关联的目标 Run。
    pub run_id: Option<RunId>,
    /// 受控映射理由，不含正文。
    pub mapping_reason: String,
}

/// 一个 prompt 键已登记的绑定与正文指纹。
#[derive(Clone, Debug)]
struct PromptBinding {
    fingerprint: String,
    turn_id: TurnId,
    run_id: RunId,
}

/// 会话当前 Run（宿主侧登记，供 abort／status／resume 定位）。
#[derive(Clone, Debug)]
struct CurrentRun {
    turn_id: TurnId,
    run_id: RunId,
}

#[derive(Default)]
struct IdentityState {
    links: Vec<IdentityLink>,
    session_turns: BTreeMap<String, Vec<TurnId>>,
    prompt_runs: BTreeMap<(String, String), PromptBinding>,
    current: BTreeMap<String, CurrentRun>,
}

/// 一次内核 Run 的工具调用背景：ToolPort 构造调用上下文所需的、v2 Loop 在每次
/// 调用时从运行上下文取得的同一组事实。按 run_id 登记，内核工具上下文工厂按
/// PrepareToolCall.run_id 取回；未登记的 Run 不构造任何工具调用（fail-closed）。
#[derive(Clone, Debug)]
pub struct RunCallContext {
    /// 发起调用的会话。
    pub session_id: SessionId,
    /// 调用方 Agent。
    pub agent_id: String,
    /// 该 Agent 的工具策略（允许／禁止名单、是否允许转后台）。
    pub tool_policy: Option<agent_runtime_contracts::execution_and_scheduling::ToolPolicy>,
}

/// run ↔ 工具调用背景登记簿。Run 结束或会话释放时移除；内部数据，不进入公开载荷。
#[derive(Default)]
pub struct RunCallContexts {
    state: Mutex<BTreeMap<RunId, RunCallContext>>,
}

impl RunCallContexts {
    /// 构造空登记簿。
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> Result<MutexGuard<'_, BTreeMap<RunId, RunCallContext>>, HostAdapterError> {
        self.state.lock().map_err(|_| {
            HostAdapterError::Kernel(KernelError::new(
                KernelErrorCode::Internal,
                "run call-context registry lock is poisoned",
            ))
        })
    }

    /// 登记一次 Run 的工具调用背景。
    pub fn register(
        &self,
        run_id: &RunId,
        context: RunCallContext,
    ) -> Result<(), HostAdapterError> {
        self.lock()?.insert(run_id.clone(), context);
        Ok(())
    }

    /// 读取一次 Run 的工具调用背景；未登记返回 None。
    pub fn get(&self, run_id: &RunId) -> Result<Option<RunCallContext>, HostAdapterError> {
        Ok(self.lock()?.get(run_id).cloned())
    }

    /// 移除一次 Run 的登记；重复移除无副作用。
    pub fn remove(&self, run_id: &RunId) -> Result<(), HostAdapterError> {
        self.lock()?.remove(run_id);
        Ok(())
    }
}

/// session↔Turn、prompt↔Run 的稳定身份登记簿。内部追溯数据，不进入公开载荷。
#[derive(Default)]
pub struct IdentityMap {
    state: Mutex<IdentityState>,
}

impl IdentityMap {
    /// 构造空登记簿。
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> Result<MutexGuard<'_, IdentityState>, HostAdapterError> {
        self.state.lock().map_err(|_| {
            HostAdapterError::Kernel(KernelError::new(
                KernelErrorCode::Internal,
                "identity registry lock is poisoned",
            ))
        })
    }

    /// 登记一次 prompt 接纳：同键同文幂等，同键异文冲突。
    pub fn register_prompt(
        &self,
        session_id: &SessionId,
        prompt_key: &str,
        fingerprint: &str,
        turn_id: &TurnId,
        run_id: &RunId,
        operation_id: &OperationId,
    ) -> Result<(), HostAdapterError> {
        let mut state = self.lock()?;
        let key = (session_id.as_str().to_owned(), prompt_key.to_owned());
        if let Some(existing) = state.prompt_runs.get(&key)
            && existing.fingerprint != fingerprint
        {
            return Err(HostAdapterError::IdentityConflict(
                "prompt key is already bound to different content".to_owned(),
            ));
        }
        state.prompt_runs.insert(
            key,
            PromptBinding {
                fingerprint: fingerprint.to_owned(),
                turn_id: turn_id.clone(),
                run_id: run_id.clone(),
            },
        );
        // 最新接纳的 Run 即会话当前 Run。
        state.current.insert(
            session_id.as_str().to_owned(),
            CurrentRun {
                turn_id: turn_id.clone(),
                run_id: run_id.clone(),
            },
        );
        let turns = state
            .session_turns
            .entry(session_id.as_str().to_owned())
            .or_default();
        if !turns.contains(turn_id) {
            turns.push(turn_id.clone());
        }
        state.links.push(IdentityLink {
            legacy_kind: "v2_session".to_owned(),
            legacy_id: session_id.as_str().to_owned(),
            turn_id: Some(turn_id.clone()),
            run_id: None,
            mapping_reason: "host prompt admission establishes one logical turn".to_owned(),
        });
        state.links.push(IdentityLink {
            legacy_kind: "v2_prompt".to_owned(),
            legacy_id: prompt_key.to_owned(),
            turn_id: Some(turn_id.clone()),
            run_id: Some(run_id.clone()),
            mapping_reason: "prompt identity maps to the admitted kernel run".to_owned(),
        });
        state.links.push(IdentityLink {
            legacy_kind: "kernel_operation".to_owned(),
            legacy_id: operation_id.as_str().to_owned(),
            turn_id: Some(turn_id.clone()),
            run_id: Some(run_id.clone()),
            mapping_reason: "idempotent admission operation".to_owned(),
        });
        Ok(())
    }

    /// 登记一条跨身份链接（如双读把 v2 run 与 kernel run 关联到同一逻辑输入）。
    pub fn register_link(&self, link: IdentityLink) -> Result<(), HostAdapterError> {
        self.lock()?.links.push(link);
        Ok(())
    }

    /// 更新会话当前 Run。
    pub fn set_current(
        &self,
        session_id: &SessionId,
        turn_id: &TurnId,
        run_id: &RunId,
    ) -> Result<(), HostAdapterError> {
        self.lock()?.current.insert(
            session_id.as_str().to_owned(),
            CurrentRun {
                turn_id: turn_id.clone(),
                run_id: run_id.clone(),
            },
        );
        Ok(())
    }

    /// 会话当前登记的 (Turn, Run)。
    pub fn current(
        &self,
        session_id: &SessionId,
    ) -> Result<Option<(TurnId, RunId)>, HostAdapterError> {
        Ok(self
            .lock()?
            .current
            .get(session_id.as_str())
            .map(|entry| (entry.turn_id.clone(), entry.run_id.clone())))
    }

    /// 会话按接纳顺序登记的 Turn 列表。
    pub fn turns_for_session(
        &self,
        session_id: &SessionId,
    ) -> Result<Vec<TurnId>, HostAdapterError> {
        Ok(self
            .lock()?
            .session_turns
            .get(session_id.as_str())
            .cloned()
            .unwrap_or_default())
    }

    /// 同一 (会话, prompt 键) 是否已登记且正文指纹一致；同键异文返回身份冲突。
    pub fn matches_prompt(
        &self,
        session_id: &SessionId,
        prompt_key: &str,
        fingerprint: &str,
    ) -> Result<bool, HostAdapterError> {
        let state = self.lock()?;
        let Some(binding) = state
            .prompt_runs
            .get(&(session_id.as_str().to_owned(), prompt_key.to_owned()))
        else {
            return Ok(false);
        };
        if binding.fingerprint != fingerprint {
            return Err(HostAdapterError::IdentityConflict(
                "prompt key is already bound to different content".to_owned(),
            ));
        }
        Ok(true)
    }

    /// prompt 键登记的目标 Turn。
    pub fn turn_for_prompt(
        &self,
        session_id: &SessionId,
        prompt_key: &str,
    ) -> Result<Option<TurnId>, HostAdapterError> {
        Ok(self
            .lock()?
            .prompt_runs
            .get(&(session_id.as_str().to_owned(), prompt_key.to_owned()))
            .map(|binding| binding.turn_id.clone()))
    }

    /// prompt 键登记的目标 Run。
    pub fn run_for_prompt(
        &self,
        session_id: &SessionId,
        prompt_key: &str,
    ) -> Result<Option<RunId>, HostAdapterError> {
        Ok(self
            .lock()?
            .prompt_runs
            .get(&(session_id.as_str().to_owned(), prompt_key.to_owned()))
            .map(|binding| binding.run_id.clone()))
    }

    /// 全部链接（内部追溯读取）。
    pub fn links(&self) -> Result<Vec<IdentityLink>, HostAdapterError> {
        Ok(self.lock()?.links.clone())
    }

    /// 与会话关联的链接（按登记顺序）：会话自身的链接，以及落在该会话
    /// 已登记 Turn 上的链接。
    pub fn links_for_session(
        &self,
        session_id: &SessionId,
    ) -> Result<Vec<IdentityLink>, HostAdapterError> {
        let state = self.lock()?;
        let session = session_id.as_str();
        let turns = state
            .session_turns
            .get(session)
            .cloned()
            .unwrap_or_default();
        Ok(state
            .links
            .iter()
            .filter(|link| {
                (link.legacy_kind == "v2_session" && link.legacy_id == session)
                    || link
                        .turn_id
                        .as_ref()
                        .is_some_and(|turn| turns.contains(turn))
            })
            .cloned()
            .collect())
    }

    /// 是否存在满足类别、旧身份与可选 turn／run 约束的链接。
    pub fn has_link(
        &self,
        legacy_kind: &str,
        legacy_id: &str,
        turn_id: Option<&TurnId>,
        run_id: Option<&RunId>,
    ) -> Result<bool, HostAdapterError> {
        Ok(self.lock()?.links.iter().any(|link| {
            link.legacy_kind == legacy_kind
                && link.legacy_id == legacy_id
                && turn_id.is_none_or(|expected| link.turn_id.as_ref() == Some(expected))
                && run_id.is_none_or(|expected| link.run_id.as_ref() == Some(expected))
        }))
    }
}

/// 装配方冻结的宿主绑定事实：主体、工具目录、策略与权限边界摘要、配置基线与缺省预算。
///
/// 工具目录摘要必须来自 ToolPort 提供方的固定目录快照；策略代次与策略／权限边界
/// 摘要必须来自 Policy 提供方事实。运行中升级不得改写本结构；变化时以新代次重建。
#[derive(Clone, Debug)]
pub struct HostBindingFacts {
    /// 调用主体（不含凭据）。
    pub subject: SubjectRef,
    /// 固定工具目录摘要。
    pub tool_catalog_digest: Digest,
    /// 策略代次。
    pub policy_generation: u64,
    /// 策略快照摘要。
    pub policy_digest: Digest,
    /// 权限边界摘要。
    pub permission_boundary_digest: Digest,
    /// 宿主配置基线（规范 JSON 投影）。
    pub config_snapshot: serde_json::Value,
    /// 缺省预算：v2 未声明限额时的宿主冻结上限（内核要求至少一项有限）。
    pub default_limits: RunLimits,
}

/// RunBinding 构造器：一次代次冻结宿主事实，逐输入冻结模型与配置投影。
pub struct BindingBuilder {
    facts: HostBindingFacts,
    subject_digest: Digest,
}

impl BindingBuilder {
    /// 校验并冻结宿主事实；任一摘要或预算非法即拒绝构造。
    pub fn new(facts: HostBindingFacts) -> Result<Self, HostAdapterError> {
        core_contracts::agent_kernel::validate_kernel_id(facts.subject.subject_id.as_str())?;
        core_contracts::agent_kernel::validate_kernel_id(&facts.subject.subject_kind)?;
        for digest_value in [
            &facts.tool_catalog_digest,
            &facts.policy_digest,
            &facts.permission_boundary_digest,
        ] {
            digest_value.validate()?;
        }
        facts.default_limits.validate()?;
        let subject_projection = serde_json::to_value(&facts.subject).map_err(|_| {
            HostAdapterError::Kernel(KernelError::new(
                KernelErrorCode::Internal,
                "subject projection failed",
            ))
        })?;
        // 主体投影无 DTO schema_version：候选默认 1（待冻结）。
        let subject_digest = digest::domain_digest(
            HOST_SUBJECT_DOMAIN,
            digest::CANDIDATE_SCHEMA_VERSION,
            &subject_projection,
        )?;
        Ok(Self {
            facts,
            subject_digest,
        })
    }

    /// 读取冻结的宿主事实。
    pub fn facts(&self) -> &HostBindingFacts {
        &self.facts
    }

    /// 为一次输入构造不可变 RunBinding；构造后不在运行中改写。
    pub fn build(&self, request: &RunAgentRequest) -> Result<RunBinding, HostAdapterError> {
        let model = model_binding(request);
        let mut config = self.facts.config_snapshot.clone();
        let prompt_projection = serde_json::json!({
            "agent_options": request.agent_options,
            "limits": request.limits,
            "steer": request.steer,
        });
        match &mut config {
            serde_json::Value::Object(map) => {
                map.insert("prompt".to_owned(), prompt_projection);
            }
            other => {
                *other = serde_json::json!({ "base": other, "prompt": prompt_projection });
            }
        }
        // 配置快照投影无 DTO schema_version：候选默认 1（待冻结）。
        let config_snapshot_digest = digest::domain_digest(
            HOST_CONFIG_DOMAIN,
            digest::CANDIDATE_SCHEMA_VERSION,
            &config,
        )?;
        let limits = map_limits(&request.limits, &self.facts.default_limits)?;
        let binding = RunBinding {
            schema_version: 1,
            subject: self.facts.subject.clone(),
            subject_digest: self.subject_digest.clone(),
            model,
            tool_catalog_digest: self.facts.tool_catalog_digest.clone(),
            policy_generation: self.facts.policy_generation,
            policy_digest: self.facts.policy_digest.clone(),
            permission_boundary_digest: self.facts.permission_boundary_digest.clone(),
            config_snapshot_digest,
            limits,
        };
        binding.validate()?;
        Ok(binding)
    }
}

/// v2 模型选择映射为内核逻辑／解析模型对。
///
/// 最小适配：宿主未显式给出解析路由时 logical 与 resolved 相同；真实的选模解析
/// （ModelSelector／会话选择）接入留待切流裁决。空提供方按未指定处理。
fn model_binding(request: &RunAgentRequest) -> ModelBinding {
    let logical = match &request.agent_options.presenter.model {
        Some(model) => core_contracts::ModelRef {
            provider_id: (!model.provider.trim().is_empty()).then(|| model.provider.clone()),
            model_id: model.model.clone(),
        },
        None => core_contracts::ModelRef {
            provider_id: None,
            model_id: "default".to_owned(),
        },
    };
    ModelBinding {
        logical: logical.clone(),
        resolved: logical,
    }
}

/// v2 LoopLimits → 内核 RunLimits：显式限额优先，缺省项用宿主冻结预算补齐。
fn map_limits(limits: &LoopLimits, defaults: &RunLimits) -> Result<RunLimits, HostAdapterError> {
    // 轮数上限只由显式 max_turns 决定，未声明时沿用宿主缺省；默认不设墙钟，
    // 人工审批等待不能触发超时。
    //
    // v2 的 max_continuations 是「本轮结束后扩展要求再来一轮」的次数上限，与工具循环
    // 是两个独立计数：工具调用之后的下一轮模型调用不算续推。因此不能把它折算成
    // 轮数上限——那样会让从未续推、只是连续调用工具的 Run 被提前终止。
    // 续推次数的上限由内核在真正发生续推时单独计数检查。
    let max_turns = limits.max_turns.map(u64::from).or(defaults.max_turns);
    let merged = RunLimits {
        max_turns,
        max_total_tokens: limits.max_tokens.or(defaults.max_total_tokens),
        // Time is not request-settable in the v2 protocol. The host must not
        // impose a short wall-clock default that expires while a person waits.
        total_time_ms: None,
    };
    merged.validate()?;
    Ok(merged)
}

/// prompt 受理回执：内核句柄＋身份链接，不含内部 fence／permit。
#[derive(Clone, Debug)]
pub struct HostPromptReceipt {
    /// 目标会话。
    pub session_id: SessionId,
    /// 本次输入的身份键。
    pub prompt_key: String,
    /// 目标 Turn。
    pub turn_id: TurnId,
    /// 幂等操作身份。
    pub operation_id: OperationId,
    /// 冻结绑定摘要（供双读核对）。
    pub binding_digest: Digest,
    /// 受理形态。
    pub disposition: HostPromptDisposition,
    /// 本次登记的身份链接。
    pub links: Vec<IdentityLink>,
    /// A replay must not become the session's current Run a second time.
    pub(super) replayed: bool,
}

/// prompt 受理形态：新 Turn 启动，或对当前 Run 的转向受理。
#[derive(Clone, Debug)]
pub enum HostPromptDisposition {
    /// 新逻辑 Turn 已接纳。
    Started(RunHandle),
    /// 转向已受理；resulting_run 为空表示命令已排队、尚未形成新 Run。
    Steered(SteerAccepted),
}

/// abort 受理回执：受理不等于执行已停止（与内核控制语义一致）。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HostAbortReceipt {
    /// 目标 Run；会话没有登记 Run 时为空。
    pub run_id: Option<RunId>,
    /// 是否受理了中止请求。
    pub accepted: bool,
}

/// 会话忙闲投影：与公开 session.status 相同的语义类别。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HostSessionStatus {
    /// 目标会话。
    pub session_id: SessionId,
    /// idle／busy／requires_action。
    pub status: VisibilityStatus,
    /// 当前登记的 Run。
    pub run_id: Option<RunId>,
    /// 快照修订。
    pub revision: Option<u64>,
}

/// 内核 RunState → 公开忙闲类别（contract_freeze.md 3.6 候选映射）。
///
/// Recovering／Reconciling／Suspended 保守投影为 busy：不得映射为 idle 或
/// completed；精确字段缺失时依赖查询而非伪造空闲。
pub fn visibility_for_state(state: RunState) -> VisibilityStatus {
    match state {
        RunState::Terminated(_) => VisibilityStatus::Idle,
        RunState::WaitingExternal => VisibilityStatus::RequiresAction,
        RunState::Admitted
        | RunState::Running
        | RunState::Committing
        | RunState::Recovering
        | RunState::Reconciling
        | RunState::Suspended => VisibilityStatus::Busy,
    }
}

/// AgentKernel 宿主适配 facade：prompt／abort／status／resume 的映射层。
///
/// 只持有契约服务句柄与冻结绑定事实；不拥有第二套 Loop，不写公开载荷。
pub struct KernelHostAdapter {
    factory: Arc<AgentKernelLoopFactoryService>,
    runtime: Arc<AgentKernelRuntimeService>,
    store: Option<Arc<AgentKernelRunStoreService>>,
    bindings: BindingBuilder,
    identity: Arc<IdentityMap>,
    call_contexts: Arc<RunCallContexts>,
    host_contexts: Option<Arc<codeagent_plugin_agent_kernel::HostContextRegistry>>,
    sessions: Option<Arc<SessionService>>,
    /// 会话→工作区解析器（宿主事件作用域登记簿）；缺席时不绑定 workspace。
    workspace_resolver: Option<WorkspaceResolver>,
}

pub(super) struct PromptAgentContext {
    pub(super) identity: agent_runtime_contracts::execution_and_scheduling::AgentIdentity,
    pub(super) generation: u64,
    pub(super) interactive: bool,
}

impl KernelHostAdapter {
    /// 以当前代次的内核服务句柄与冻结绑定事实构造 facade。
    pub fn new(
        factory: Arc<AgentKernelLoopFactoryService>,
        runtime: Arc<AgentKernelRuntimeService>,
        store: Option<Arc<AgentKernelRunStoreService>>,
        bindings: BindingBuilder,
    ) -> Self {
        Self::with_call_contexts(
            factory,
            runtime,
            store,
            bindings,
            Arc::new(RunCallContexts::new()),
        )
    }

    /// 以调用方持有并已接入 ToolPort 的调用背景登记簿构造 facade。
    /// 生产装配必须用本构造器：ToolPort 上下文工厂与 facade 必须共享同一登记簿。
    pub fn with_call_contexts(
        factory: Arc<AgentKernelLoopFactoryService>,
        runtime: Arc<AgentKernelRuntimeService>,
        store: Option<Arc<AgentKernelRunStoreService>>,
        bindings: BindingBuilder,
        call_contexts: Arc<RunCallContexts>,
    ) -> Self {
        Self {
            factory,
            runtime,
            store,
            bindings,
            identity: Arc::new(IdentityMap::new()),
            call_contexts,
            host_contexts: None,
            sessions: None,
            workspace_resolver: None,
        }
    }

    /// Requires durable input confirmation from the session owner before admission.
    pub fn with_session_history(mut self, sessions: Arc<SessionService>) -> Self {
        self.sessions = Some(sessions);
        self
    }

    async fn confirm_input(
        &self,
        session_id: &SessionId,
        operation_id: &OperationId,
        prompt: &agent_runtime_contracts::execution_and_scheduling::Prompt,
        message_id: Option<&str>,
        fingerprint: &str,
        binding: &RunBinding,
    ) -> Result<Option<ConfirmedInputRef>, HostAdapterError> {
        let Some(sessions) = &self.sessions else {
            return Ok(None);
        };
        // The HTTP receipt, transcript, live user events and assistant parent
        // must all name the same message. Internal callers may omit the ID.
        let input_id = message_id
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("input-{operation_id}"));
        let request_digest = digest::domain_digest(
            "agent_kernel.host.confirmed_input.v1",
            digest::CANDIDATE_SCHEMA_VERSION,
            &serde_json::json!({ "input": fingerprint, "binding": binding }),
        )?;
        let mut meta = BTreeMap::new();
        meta.insert("isUserPrompt".to_owned(), serde_json::Value::Bool(true));
        if !prompt.parts.is_empty() {
            meta.insert("promptParts".to_owned(), serde_json::json!(prompt.parts));
        }
        let message = Message::User(ConversationMessage {
            head: MessageHead {
                id: MessageId(input_id.clone()),
                uuid: String::new(),
                timestamp: String::new(),
                is_persist: true,
                is_mute: false,
                meta,
            },
            subtype: None,
            content: vec![MessageBlock::Text {
                text: prompt.text.clone(),
            }],
            model_response_id: None,
            usage: None,
            synthesized: false,
            is_api_error: false,
            stop_reason: None,
        });
        let append = || {
            sessions.api.append_confirmed_message(
                session_id,
                message.clone(),
                operation_id.as_str().to_owned(),
                request_digest.value.clone(),
            )
        };
        let mut result = append().await;
        if matches!(
            result,
            Err(ConfirmedMessageError::Write(
                MessageWriteError::SessionNotFound
            ))
        ) {
            sessions
                .api
                .open_session(session_id, None, None)
                .await
                .map_err(|_| {
                    KernelError::new(
                        KernelErrorCode::NotReady,
                        "unable to restore the conversation",
                    )
                })?;
            result = append().await;
        }
        let receipt = result.map_err(|error| {
            let code = match error {
                ConfirmedMessageError::OperationConflict => KernelErrorCode::IdempotencyConflict,
                ConfirmedMessageError::InvalidInput => KernelErrorCode::InvalidInput,
                ConfirmedMessageError::NotReady | ConfirmedMessageError::Write(_) => {
                    KernelErrorCode::NotReady
                }
            };
            KernelError::new(code, "unable to confirm the conversation input")
        })?;
        Ok(Some(ConfirmedInputRef {
            conversation_id: session_id.as_str().into(),
            input_id: input_id.into(),
            operation_id: operation_id.clone(),
            revision: ConversationRevision(receipt.revision),
        }))
    }

    /// 注入会话→工作区解析器，使内核业务事件按会话归属进入对应 workspace 流。
    pub fn with_workspace_resolver(mut self, resolver: WorkspaceResolver) -> Self {
        self.workspace_resolver = Some(resolver);
        self
    }

    /// Attach the trusted host-context registry published by the kernel plugin.
    pub fn with_host_contexts(
        mut self,
        contexts: Arc<codeagent_plugin_agent_kernel::HostContextRegistry>,
    ) -> Self {
        self.host_contexts = Some(contexts);
        self
    }

    /// Register the real Agent instance and effective options before a Run starts.
    #[allow(clippy::too_many_arguments)]
    pub fn register_loop_context(
        &self,
        session_id: &SessionId,
        turn_id: &TurnId,
        run_id: &core_contracts::agent_kernel::RunId,
        identity: agent_runtime_contracts::execution_and_scheduling::AgentIdentity,
        generation: u64,
        options: &agent_runtime_contracts::execution_and_scheduling::AgentOptions,
        interactive: bool,
        workspace: Option<String>,
        input_message_id: Option<String>,
    ) {
        use agent_runtime_contracts::execution_and_scheduling::AgentContext;
        use codeagent_plugin_agent_kernel::r#loop::{LoopHostContext, LoopHostContexts};
        let Some(registry) = &self.host_contexts else {
            return;
        };
        let agent_context = Arc::new(AgentContext {
            identity,
            generation,
            agent_id: options.agent_id.clone(),
            parent_agent_id: options.parent_agent_id.clone(),
            agent_name: options.agent_name.clone(),
            agent_type: options.agent_type.clone(),
            mode: None,
            agent_kind: options.agent_kind,
            system_prompt: options.system_prompt.clone(),
            extras: Some(options.extras.clone()),
            presenter: options.presenter.clone(),
            source: Some(options.source.clone()),
            interactive,
            inheritance_tree: None,
        });
        registry.register(
            LoopHostContext {
                session_id: session_id.clone(),
                run_id: run_id.clone(),
                input_message_id,
                workspace,
                agent_context,
            },
            turn_id.clone(),
        );
    }

    /// 身份登记簿（内部追溯读取）。
    pub fn identity(&self) -> &IdentityMap {
        &self.identity
    }

    /// 共享身份登记簿句柄（PR-8 迁移协调器复用同一登记簿）。
    pub fn shared_identity(&self) -> Arc<IdentityMap> {
        Arc::clone(&self.identity)
    }

    /// 工具调用背景登记簿共享句柄（ToolPort 上下文工厂按 run_id 取回）。
    pub fn shared_call_contexts(&self) -> Arc<RunCallContexts> {
        Arc::clone(&self.call_contexts)
    }

    /// 内核运行时服务句柄（PR-8 切流协调器复用 cancel/snapshot 收束路径）。
    pub fn runtime_service(&self) -> Arc<AgentKernelRuntimeService> {
        Arc::clone(&self.runtime)
    }

    /// RunStore 只读接缝（PR-8 切流事实核对）；未装配时为空。
    pub fn store_service(&self) -> Option<Arc<AgentKernelRunStoreService>> {
        self.store.clone()
    }

    /// 冻结绑定构造器。
    pub fn bindings(&self) -> &BindingBuilder {
        &self.bindings
    }

    /// 映射一次公开 prompt 提交：steer 语义作用于会话当前 Run，否则接纳新 Turn。
    pub async fn prompt(
        &self,
        request: RunAgentRequest,
        message_id: Option<&str>,
    ) -> Result<HostPromptReceipt, HostAdapterError> {
        self.prompt_with_context(request, message_id, None).await
    }

    pub(super) async fn prompt_with_context(
        &self,
        request: RunAgentRequest,
        message_id: Option<&str>,
        context: Option<PromptAgentContext>,
    ) -> Result<HostPromptReceipt, HostAdapterError> {
        let session_id = request.session_id.clone();
        validate_session(&session_id)?;
        let prompt_key = prompt_key_for(&request, message_id);
        let fingerprint = prompt_fingerprint(&request)?;
        let turn_id = turn_id_for(&session_id, &prompt_key)?;
        let operation_id = operation_id_for(&session_id, &prompt_key)?;
        let binding = self.bindings.build(&request)?;
        let binding_digest = digest::run_binding_digest(&binding)?;
        let run_id = codeagent_plugin_agent_kernel::r#loop::run_id_for(&operation_id);

        let known_prompt = self
            .identity
            .matches_prompt(&session_id, &prompt_key, &fingerprint)?;
        // A terminal Run may only be in RunStore after restart. Check the original
        // admission before interpreting a late retry as input for a newer Run.
        let replayed = if self.sessions.is_some() && self.store.is_some() {
            match self.snapshot_for_turn(&turn_id, run_id.clone()).await {
                Ok(_) => true,
                Err(HostAdapterError::Kernel(error))
                    if error.code == KernelErrorCode::RunNotFound =>
                {
                    false
                }
                Err(error) => return Err(error),
            }
        } else {
            false
        };
        let idempotent_retry = known_prompt || replayed;
        if !idempotent_retry
            && let Some((current_turn, current_run)) = self.identity.current(&session_id)?
        {
            let snapshot = self.runtime.api.snapshot(current_run.clone()).await;
            if let Ok(snapshot) = snapshot
                && !matches!(snapshot.state, RunState::Terminated(_))
            {
                let intent = match request.steer {
                    Some(false) => SteerIntent::AfterTurn,
                    _ => SteerIntent::Interject,
                };
                let steer_operation = control_operation_id("steer", &current_turn, &prompt_key)?;
                let confirmed_input = self
                    .confirm_input(
                        &session_id,
                        &steer_operation,
                        &request.prompt,
                        request.input_id.as_deref(),
                        &fingerprint,
                        &snapshot.binding,
                    )
                    .await?;
                let accepted = self
                    .runtime
                    .api
                    .steer(SteerRunRequest {
                        confirmed_input,
                        turn_id: current_turn.clone(),
                        operation_id: steer_operation,
                        input: request.prompt.text.clone(),
                        intent,
                    })
                    .await?;
                if let Some(handle) = &accepted.resulting_run {
                    self.call_contexts.register(
                        &handle.run_id,
                        RunCallContext {
                            session_id: session_id.clone(),
                            agent_id: request.agent_options.agent_id.as_str().to_owned(),
                            tool_policy: request.agent_options.presenter.tool_policy.clone(),
                        },
                    )?;
                    self.identity.register_prompt(
                        &session_id,
                        &prompt_key,
                        &fingerprint,
                        &handle.turn_id,
                        &handle.run_id,
                        &accepted.operation_id,
                    )?;
                }
                // 排队中的转向尚未形成新 Run：后继链接由宿主在观察到
                // resulting_run（订阅或后续查询）时补登记，本层不预造身份。
                let links = self.identity.links_for_session(&session_id)?;
                return Ok(HostPromptReceipt {
                    session_id,
                    prompt_key,
                    turn_id: accepted.turn_id.clone(),
                    operation_id: accepted.operation_id.clone(),
                    binding_digest,
                    disposition: HostPromptDisposition::Steered(accepted),
                    links,
                    replayed: false,
                });
            }
        }

        let confirmed_input = self
            .confirm_input(
                &session_id,
                &operation_id,
                &request.prompt,
                request.input_id.as_deref(),
                &fingerprint,
                &binding,
            )
            .await?;
        if !replayed && let Some(context) = context {
            let workspace = self
                .workspace_resolver
                .as_ref()
                .and_then(|resolve| resolve(&session_id));
            self.register_loop_context(
                &session_id,
                &turn_id,
                &run_id,
                context.identity,
                context.generation,
                &request.agent_options,
                context.interactive,
                workspace,
                confirmed_input
                    .as_ref()
                    .map(|input| input.input_id.as_str().to_owned()),
            );
        }
        let handle = self
            .factory
            .api
            .start(StartRunRequest {
                confirmed_input,
                schema_version: 1,
                operation_id: operation_id.clone(),
                turn_id: turn_id.clone(),
                input: request.prompt.text.clone(),
                binding,
            })
            .await?;
        if !replayed {
            self.call_contexts.register(
                &handle.run_id,
                RunCallContext {
                    session_id: session_id.clone(),
                    agent_id: request.agent_options.agent_id.as_str().to_owned(),
                    tool_policy: request.agent_options.presenter.tool_policy.clone(),
                },
            )?;
            self.identity.register_prompt(
                &session_id,
                &prompt_key,
                &fingerprint,
                &turn_id,
                &handle.run_id,
                &operation_id,
            )?;
        }
        let links = self.identity.links_for_session(&session_id)?;
        Ok(HostPromptReceipt {
            session_id,
            prompt_key,
            turn_id,
            operation_id,
            binding_digest,
            disposition: HostPromptDisposition::Started(handle),
            links,
            replayed,
        })
    }

    pub(super) async fn snapshot_for_turn(
        &self,
        turn_id: &TurnId,
        run_id: RunId,
    ) -> Result<RunSnapshot, HostAdapterError> {
        if let Some(store) = &self.store {
            return Ok(store
                .api
                .load(LoadRun {
                    turn_id: turn_id.clone(),
                    run_id,
                })
                .await?);
        }
        self.snapshot(run_id).await
    }

    /// 显式转向映射：把新输入按给定意图交给会话当前 Turn 的唯一 LoopDriver。
    ///
    /// 当前 Run 已终态时 Interject／AfterTurn 立即接纳后继 Run（复用固定绑定）；
    /// 未终态时命令排队，由驱动在事实边界收束。没有登记 Run 时按输入错误拒绝。
    ///
    /// 转向登记的正文指纹是转向输入正文的摘要；同一 prompt 键跨转向与 prompt
    /// 复用时按同键异文冲突处理（保守拒绝，不静默合并）。排队转向的后继 Run
    /// 身份与转向幂等细则待切流设计裁决。
    pub async fn steer(
        &self,
        session_id: &SessionId,
        input: String,
        prompt_key: &str,
        intent: SteerIntent,
    ) -> Result<SteerAccepted, HostAdapterError> {
        validate_session(session_id)?;
        let Some((current_turn, current_run)) = self.identity.current(session_id)? else {
            return Err(HostAdapterError::InvalidInput(
                "session has no current run to steer".to_owned(),
            ));
        };
        let operation_id = control_operation_id("steer", &current_turn, prompt_key)?;
        let confirmed_input = if self.sessions.is_some() {
            let snapshot = self.runtime.api.snapshot(current_run).await?;
            let fingerprint = digest::canonical_json(&serde_json::json!({
                "input": input,
                "intent": intent,
            }))?;
            self.confirm_input(
                session_id,
                &operation_id,
                &agent_runtime_contracts::execution_and_scheduling::Prompt::text(&input),
                None,
                &fingerprint,
                &snapshot.binding,
            )
            .await?
        } else {
            None
        };
        let accepted = self
            .runtime
            .api
            .steer(SteerRunRequest {
                confirmed_input,
                turn_id: current_turn.clone(),
                operation_id,
                input: input.clone(),
                intent,
            })
            .await?;
        if let Some(handle) = &accepted.resulting_run {
            let fingerprint = digest::sha256_hex(input.as_bytes());
            self.identity.register_prompt(
                session_id,
                prompt_key,
                &fingerprint,
                &handle.turn_id,
                &handle.run_id,
                &accepted.operation_id,
            )?;
        }
        Ok(accepted)
    }

    /// 映射一次公开 abort：取消会话当前 Run；没有活动 Run 时按未受理返回。
    pub async fn abort(
        &self,
        session_id: &SessionId,
    ) -> Result<HostAbortReceipt, HostAdapterError> {
        validate_session(session_id)?;
        let Some((turn_id, run_id)) = self.identity.current(session_id)? else {
            return Ok(HostAbortReceipt {
                run_id: None,
                accepted: false,
            });
        };
        let snapshot = match self.runtime.api.snapshot(run_id.clone()).await {
            Ok(snapshot) => snapshot,
            Err(error) if error.code == KernelErrorCode::RunNotFound => {
                return Ok(HostAbortReceipt {
                    run_id: Some(run_id),
                    accepted: false,
                });
            }
            Err(error) => return Err(error.into()),
        };
        if matches!(snapshot.state, RunState::Terminated(_)) {
            return Ok(HostAbortReceipt {
                run_id: Some(run_id),
                accepted: false,
            });
        }
        let operation_id = control_operation_id("abort", &turn_id, run_id.as_str())?;
        match self
            .runtime
            .api
            .cancel(CancelRunRequest {
                run_id: run_id.clone(),
                operation_id,
                reason: "host abort".to_owned(),
            })
            .await
        {
            Ok(_) => Ok(HostAbortReceipt {
                run_id: Some(run_id),
                accepted: true,
            }),
            Err(error) if error.code == KernelErrorCode::RunNotFound => Ok(HostAbortReceipt {
                run_id: Some(run_id),
                accepted: false,
            }),
            Err(error) => Err(error.into()),
        }
    }

    /// 映射一次公开 status：会话忙闲投影，不暴露内部 Run 状态枚举。
    pub async fn status(
        &self,
        session_id: &SessionId,
    ) -> Result<HostSessionStatus, HostAdapterError> {
        validate_session(session_id)?;
        let idle = HostSessionStatus {
            session_id: session_id.clone(),
            status: VisibilityStatus::Idle,
            run_id: None,
            revision: None,
        };
        let Some((_, run_id)) = self.identity.current(session_id)? else {
            return Ok(idle);
        };
        match self.runtime.api.snapshot(run_id.clone()).await {
            Ok(snapshot) => Ok(HostSessionStatus {
                session_id: session_id.clone(),
                status: visibility_for_state(snapshot.state),
                run_id: Some(run_id),
                revision: Some(snapshot.revision),
            }),
            Err(error) if error.code == KernelErrorCode::RunNotFound => Ok(HostSessionStatus {
                run_id: Some(run_id),
                ..idle
            }),
            Err(error) => Err(error.into()),
        }
    }

    /// 映射一次公开 resume：以当前快照修订接管会话当前 Run。
    pub async fn resume(&self, session_id: &SessionId) -> Result<RunHandle, HostAdapterError> {
        validate_session(session_id)?;
        let Some((_, run_id)) = self.identity.current(session_id)? else {
            return Err(HostAdapterError::InvalidInput(
                "session has no registered run to resume".to_owned(),
            ));
        };
        self.resume_run(run_id).await
    }

    /// 按 Run 接管：终态 Run 幂等返回原句柄；否则以当前修订换发新 fence。
    pub async fn resume_run(&self, run_id: RunId) -> Result<RunHandle, HostAdapterError> {
        let snapshot = self.runtime.api.snapshot(run_id.clone()).await?;
        // The host must supply the current trusted identity. A remembered RunId
        // does not authorize takeover, even when it names a terminal receipt.
        if snapshot.binding.subject != self.bindings.facts.subject
            || snapshot.binding.subject_digest != self.bindings.subject_digest
        {
            return Err(HostAdapterError::Kernel(KernelError::new(
                KernelErrorCode::SubjectChanged,
                "current host subject does not own the run",
            )));
        }
        if matches!(snapshot.state, RunState::Terminated(_)) {
            return Ok(snapshot.handle);
        }
        let key = format!("{}@{}", run_id.as_str(), snapshot.revision);
        let operation_id = control_operation_id("resume", &snapshot.handle.turn_id, &key)?;
        let handle = self
            .factory
            .api
            .resume(ResumeRunRequest {
                schema_version: 1,
                operation_id,
                run_id,
                expected_revision: snapshot.revision,
            })
            .await?;
        Ok(handle)
    }

    /// 只读快照透传（双读与宿主观测用）。
    pub async fn snapshot(&self, run_id: RunId) -> Result<RunSnapshot, HostAdapterError> {
        Ok(self.runtime.api.snapshot(run_id).await?)
    }

    /// 只读回复投影：从已提交事实读回最后一轮模型正文，不驱动执行。
    pub async fn committed_reply(
        &self,
        turn_id: &TurnId,
        run_id: &RunId,
    ) -> Result<Option<String>, HostAdapterError> {
        let store = self.store.as_ref().ok_or_else(|| {
            HostAdapterError::Kernel(KernelError::new(
                KernelErrorCode::NotReady,
                "run store read seam is not attached",
            ))
        })?;
        let page = store
            .api
            .history(HistoryQuery {
                turn_id: turn_id.clone(),
                run_id: Some(run_id.clone()),
                after_commit_seq: None,
                limit: 1_000,
            })
            .await?;
        let mut reply = None;
        for envelope in &page.facts {
            if let DurableFact::ModelResponseCommitted { content, .. } = &envelope.fact {
                let text: String = content
                    .iter()
                    .filter_map(|block| match block {
                        ModelBlock::Text(text) => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("");
                reply = Some(text);
            }
        }
        Ok(reply)
    }
}

#[cfg(test)]
#[path = "../tests/unit/service/agent_kernel/host_adapter/tests.rs"]
mod tests;
