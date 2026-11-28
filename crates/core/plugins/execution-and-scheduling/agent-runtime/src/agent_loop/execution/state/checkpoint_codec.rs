//! 审批检查点的版本、完整性、归属和恢复条件。

use super::{CheckpointData, CheckpointTime, Owner, Progress, TurnCheckpoint};
use crate::codeagent_plugin_agent_runtime::agent_loop::{
    Budget, KernelContext, KernelLimits, KernelMessage, KernelTurnInput, KernelUsage, TextToolCall,
    TurnMachine,
};
use core_contracts::{ApprovalId, ErrorCategory, TurnState};
use ed25519_dalek::{Signature, Signer, SigningKey};
use serde::{
    Deserialize, Serialize,
    de::{DeserializeOwned, IgnoredAny},
};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use thiserror::Error;

const SCHEMA_VERSION: u32 = 1;
const MAX_RECORD_BYTES: usize = 16 * 1024 * 1024;
const SIGNATURE_DOMAIN: &[u8] = b"CodeAgent kernel approval checkpoint v1\0";
const MAX_TURN_DURATION: Duration = Duration::from_secs(1800);

/// 应用注入持久且独立保存的签名密钥。记录包含可读取的已持久上下文。
#[derive(Clone)]
pub struct CheckpointSealKey(Arc<SigningKey>);

impl CheckpointSealKey {
    pub fn new(secret: [u8; 32]) -> Self {
        Self(Arc::new(SigningKey::from_bytes(&secret)))
    }
}

#[derive(Debug, Eq, Error, PartialEq)]
pub enum CheckpointError {
    #[error("invalid checkpoint format or payload")]
    Malformed,
    #[error("incompatible checkpoint schema")]
    Incompatible,
    #[error("checkpoint signature verification failed")]
    Integrity,
    #[error("checkpoint timing cannot be reconstructed")]
    Timing,
    #[error("checkpoint deadline expired")]
    Expired,
    #[error("checkpoint does not match the current turn")]
    Conflict,
    #[error("checkpoint turn has been cancelled")]
    Cancelled,
}

/// 隔离宿主正在观察的等待版本，供签名时限校验使用。
#[derive(Clone, Copy)]
pub struct WaitingCheckpointBinding<'a> {
    pub turn_id: &'a str,
    pub session_id: &'a str,
    pub workspace_id: &'a str,
    pub subject_id: &'a str,
    pub waiting_version: i64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Envelope<Body, Tag> {
    schema_version: u32,
    body: Body,
    signature: Tag,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Payload<Messages> {
    owner: OwnerWire,
    pause_version: i64,
    budget: Budget,
    limits: KernelLimits,
    timing: CheckpointTime,
    initial_messages: usize,
    messages: Messages,
    usage: KernelUsage,
    approval_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    approval_binding: Option<[u8; 32]>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct OwnerWire {
    turn_id: String,
    session_id: String,
    workspace_id: Option<String>,
    subject_id: String,
    plugin_id: Option<String>,
    plugin_version: Option<String>,
}

impl TurnCheckpoint {
    /// 封存已执行进度和原始预算。取消标记与单调时钟对象不写入记录。
    pub fn encode(&self, key: &CheckpointSealKey) -> Result<String, CheckpointError> {
        let data = &self.0;
        if Instant::now() >= data.deadline {
            return Err(CheckpointError::Expired);
        }
        let timing = data.timing.ok_or(CheckpointError::Timing)?;
        timing.restore(data.limits.turn_timeout.min(MAX_TURN_DURATION))?;
        let payload = Payload {
            owner: OwnerWire::from_owner(&data.owner)?,
            pause_version: data.pause_version,
            budget: data.budget,
            limits: data.limits,
            timing,
            initial_messages: data.progress.initial_messages,
            messages: &data.progress.messages,
            usage: data.progress.usage,
            approval_id: data.approval_id.to_string(),
            approval_binding: data.approval_binding,
        };
        let body = serde_json::to_string(&payload).map_err(|_| CheckpointError::Malformed)?;
        if body.len() >= MAX_RECORD_BYTES {
            return Err(CheckpointError::Malformed);
        }
        let signature = hex::encode(key.0.sign(&signature_input(&body)).to_bytes());
        let encoded = serde_json::to_string(&Envelope {
            schema_version: SCHEMA_VERSION,
            body,
            signature,
        })
        .map_err(|_| CheckpointError::Malformed)?;
        if encoded.len() > MAX_RECORD_BYTES {
            return Err(CheckpointError::Malformed);
        }
        Ok(encoded)
    }

    /// 先核对完整性，再解释已签名的业务字段。读取成功不等于审批通过。
    pub fn decode(key: &CheckpointSealKey, encoded: &str) -> Result<Self, CheckpointError> {
        decode_payload::<Vec<KernelMessage>>(key, encoded)?.into_checkpoint()
    }

    /// 校验等待记录的完整性、身份及原始时限。None 表示已确认过期。
    pub fn waiting_deadline(
        key: &CheckpointSealKey,
        encoded: &str,
        binding: WaitingCheckpointBinding<'_>,
    ) -> Result<Option<Instant>, CheckpointError> {
        let payload = waiting_payload(key, encoded, binding)?;
        match payload
            .timing
            .restore(payload.limits.turn_timeout.min(MAX_TURN_DURATION))
        {
            Ok(deadline) => Ok(Some(deadline)),
            Err(CheckpointError::Expired) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// 读取签名的持久审批标识。即使运行时限已过，仍可执行之前提交的拒绝决定。
    pub fn waiting_runtime_approval_id(
        key: &CheckpointSealKey,
        encoded: &str,
        binding: WaitingCheckpointBinding<'_>,
    ) -> Result<ApprovalId, CheckpointError> {
        let payload = waiting_payload(key, encoded, binding)?;
        if payload.approval_binding.is_none() {
            return Err(CheckpointError::Conflict);
        }
        Ok(payload.approval_id.into())
    }

    /// 只核对续期候选身份和原 Turn 时限，读取过程不恢复工具或模型消息。
    pub fn validate_renewal_candidate(
        key: &CheckpointSealKey,
        encoded: &str,
        binding: WaitingCheckpointBinding<'_>,
        approval_id: &str,
    ) -> Result<(), CheckpointError> {
        let payload = waiting_payload(key, encoded, binding)?;
        if payload.approval_binding.is_none() || payload.approval_id != approval_id {
            return Err(CheckpointError::Conflict);
        }
        payload
            .timing
            .restore(payload.limits.turn_timeout.min(MAX_TURN_DURATION))?;
        Ok(())
    }

    /// 应用在提交 WaitingApproval 到 Running 的版本化迁移前调用。
    pub fn validate_waiting(
        &self,
        turn: &TurnMachine,
        context: &KernelContext,
    ) -> Result<(), CheckpointError> {
        self.validate_boundary(turn, context, TurnState::WaitingApproval, 1)
    }

    /// 为已因审批过期而暂停的 Turn 换发审批。检查点原进度、预算及时限不变。
    pub fn renew_approval(
        &mut self,
        turn: &TurnMachine,
        context: &KernelContext,
        id: ApprovalId,
    ) -> Result<(), CheckpointError> {
        self.validate_boundary(turn, context, TurnState::Suspended, 2)?;
        if !self.0.restored
            || self.0.approval_binding.is_none()
            || self.0.approval_id == id
            || !valid_identity(id.as_str())
            || turn.state_version.checked_add(2).is_none()
        {
            return Err(CheckpointError::Conflict);
        }
        self.0.approval_id = id;
        self.0.pause_version = turn.state_version;
        Ok(())
    }

    pub(in crate::codeagent_plugin_agent_runtime::agent_loop::execution) fn validate_resuming(
        &self,
        turn: &TurnMachine,
        context: &KernelContext,
    ) -> Result<(), ErrorCategory> {
        self.validate_boundary(turn, context, TurnState::Running, 2)
            .map_err(|error| match error {
                CheckpointError::Cancelled => ErrorCategory::Cancelled,
                CheckpointError::Expired => ErrorCategory::Timeout,
                _ => ErrorCategory::Conflict,
            })
    }

    fn validate_boundary(
        &self,
        turn: &TurnMachine,
        context: &KernelContext,
        expected_state: TurnState,
        version_offset: i64,
    ) -> Result<(), CheckpointError> {
        let saved = &self.0;
        let expected_version = saved.pause_version.checked_add(version_offset);
        let expected_budget = saved.budget;
        let fresh_budget = Budget::new(expected_budget.max_steps, expected_budget.max_tool_calls);
        if turn.state != expected_state
            || Some(turn.state_version) != expected_version
            || Owner::new(turn, &context.call) != saved.owner
            || context.call.turn_id.as_ref() != Some(&turn.turn_id)
            || !valid_identity(context.call.request_id.as_str())
            || !valid_identity(context.call.trace_id.as_str())
            || context.limits != saved.limits
            || (turn.budget != expected_budget && turn.budget != fresh_budget)
        {
            return Err(CheckpointError::Conflict);
        }
        if turn.is_cancelled() || context.call.is_cancelled() {
            return Err(CheckpointError::Cancelled);
        }
        if Instant::now() >= saved.deadline.min(context.call.deadline) {
            return Err(CheckpointError::Expired);
        }
        Ok(())
    }
}

fn waiting_payload(
    key: &CheckpointSealKey,
    encoded: &str,
    binding: WaitingCheckpointBinding<'_>,
) -> Result<Payload<IgnoredAny>, CheckpointError> {
    // 过期和拒绝观察只读取封存的身份和时限，跳过消息和工具恢复。
    let payload = decode_payload::<IgnoredAny>(key, encoded)?;
    payload.owner.validate()?;
    if payload.pause_version < 2 || !valid_identity(&payload.approval_id) {
        return Err(CheckpointError::Malformed);
    }
    if payload.pause_version.checked_add(1) != Some(binding.waiting_version)
        || payload.owner.turn_id != binding.turn_id
        || payload.owner.session_id != binding.session_id
        || payload.owner.workspace_id.as_deref() != Some(binding.workspace_id)
        || payload.owner.subject_id != binding.subject_id
    {
        return Err(CheckpointError::Conflict);
    }
    Ok(payload)
}

fn decode_payload<Messages: DeserializeOwned>(
    key: &CheckpointSealKey,
    encoded: &str,
) -> Result<Payload<Messages>, CheckpointError> {
    if encoded.len() > MAX_RECORD_BYTES {
        return Err(CheckpointError::Malformed);
    }
    let envelope: Envelope<String, String> =
        serde_json::from_str(encoded).map_err(|_| CheckpointError::Malformed)?;
    if envelope.schema_version != SCHEMA_VERSION {
        return Err(CheckpointError::Incompatible);
    }
    let mut signature = [0; 64];
    hex::decode_to_slice(envelope.signature, &mut signature)
        .map_err(|_| CheckpointError::Integrity)?;
    key.0
        .verifying_key()
        .verify_strict(
            &signature_input(&envelope.body),
            &Signature::from_bytes(&signature),
        )
        .map_err(|_| CheckpointError::Integrity)?;
    serde_json::from_str(&envelope.body).map_err(|_| CheckpointError::Malformed)
}

impl Payload<Vec<KernelMessage>> {
    fn into_checkpoint(self) -> Result<TurnCheckpoint, CheckpointError> {
        let valid_budget = self.budget.used_steps > 0
            && self.budget.used_steps < self.budget.max_steps
            && self.budget.used_tool_calls <= self.budget.max_tool_calls
            && self.budget.used_steps == self.budget.used_tool_calls;
        let valid_usage = self.usage.cached_input_tokens <= self.usage.input_tokens
            && self
                .usage
                .input_tokens
                .checked_add(self.usage.output_tokens)
                .is_some_and(|tokens| tokens < u128::from(self.limits.max_tokens))
            && self.usage.cost_micros <= u128::from(self.limits.max_cost_micros);
        if self.pause_version < 2
            || self.pause_version.checked_add(2).is_none()
            || !valid_budget
            || !valid_usage
            || !valid_identity(&self.approval_id)
        {
            return Err(CheckpointError::Malformed);
        }
        let call = validate_generated_messages(
            &self.messages,
            self.initial_messages,
            self.budget.used_tool_calls,
        )?;
        let deadline = self
            .timing
            .restore(self.limits.turn_timeout.min(MAX_TURN_DURATION))?;
        let mut progress = Progress::from_input(
            KernelTurnInput {
                messages: self.messages,
            },
            self.limits.max_context_bytes,
        )
        .map_err(|_| CheckpointError::Malformed)?;
        progress.initial_messages = self.initial_messages;
        progress.usage = self.usage;
        Ok(TurnCheckpoint(Box::new(CheckpointData {
            owner: self.owner.into_owner()?,
            budget: self.budget,
            limits: self.limits,
            deadline,
            timing: Some(self.timing),
            pause_version: self.pause_version,
            restored: true,
            progress,
            call,
            approval_id: self.approval_id.into(),
            approval_binding: self.approval_binding,
        })))
    }
}

fn validate_generated_messages(
    messages: &[KernelMessage],
    initial: usize,
    used_tool_calls: u32,
) -> Result<TextToolCall, CheckpointError> {
    let (input, generated) = messages
        .split_at_checked(initial)
        .ok_or(CheckpointError::Malformed)?;
    let expected = u64::from(used_tool_calls) * 2 - 1;
    if generated.len() as u64 != expected
        || !input
            .iter()
            .any(|message| matches!(message, KernelMessage::User(text) if !text.trim().is_empty()))
    {
        return Err(CheckpointError::Malformed);
    }
    let Some((KernelMessage::ToolCall(pending), completed)) = generated.split_last() else {
        return Err(CheckpointError::Malformed);
    };
    // 每个已执行步骤恰好有一条对应反馈，待审批的最后一步还没有结果。
    for pair in completed.as_chunks::<2>().0 {
        if !matches!(pair, [KernelMessage::ToolCall(call), KernelMessage::ToolResult { call_id, .. }] if &call.call_id == call_id)
        {
            return Err(CheckpointError::Malformed);
        }
    }
    Ok(pending.clone())
}

impl OwnerWire {
    fn from_owner(owner: &Owner) -> Result<Self, CheckpointError> {
        let scope = Self {
            turn_id: owner.turn_id.to_string(),
            session_id: owner
                .session_id
                .as_ref()
                .ok_or(CheckpointError::Malformed)?
                .to_string(),
            workspace_id: owner.workspace_id.as_ref().map(ToString::to_string),
            subject_id: owner.subject_id.to_string(),
            plugin_id: owner.plugin_id.as_ref().map(ToString::to_string),
            plugin_version: owner.plugin_version.as_ref().map(ToString::to_string),
        };
        scope.validate()?;
        Ok(scope)
    }

    fn into_owner(self) -> Result<Owner, CheckpointError> {
        self.validate()?;
        Ok(Owner {
            turn_id: self.turn_id.into(),
            session_id: Some(self.session_id.into()),
            workspace_id: self.workspace_id.map(Into::into),
            subject_id: self.subject_id.into(),
            plugin_id: self.plugin_id.map(Into::into),
            plugin_version: self.plugin_version.map(Into::into),
        })
    }

    fn validate(&self) -> Result<(), CheckpointError> {
        if self.plugin_id.is_some() != self.plugin_version.is_some()
            || [
                Some(self.turn_id.as_str()),
                Some(self.session_id.as_str()),
                Some(self.subject_id.as_str()),
                self.workspace_id.as_deref(),
                self.plugin_id.as_deref(),
                self.plugin_version.as_deref(),
            ]
            .into_iter()
            .flatten()
            .any(|value| !valid_identity(value))
        {
            return Err(CheckpointError::Malformed);
        }
        Ok(())
    }
}

fn signature_input(body: &str) -> Vec<u8> {
    let mut input = Vec::with_capacity(SIGNATURE_DOMAIN.len() + body.len());
    input.extend_from_slice(SIGNATURE_DOMAIN);
    input.extend_from_slice(body.as_bytes());
    input
}

fn valid_identity(identity: &str) -> bool {
    !identity.trim().is_empty() && !identity.chars().any(char::is_control)
}
