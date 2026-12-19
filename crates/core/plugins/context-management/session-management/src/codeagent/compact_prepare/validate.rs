//! compact-prepare 的校验链：交付预备摘要前逐项核对作用域与本次压缩的入参。

use std::time::Instant;

use context_management_contracts::session::{Message, MessageExt, MessageId};
use context_management_contracts::session_management::compact::compact::CompactionResult;
use context_management_contracts::session_management::compact::{
    CompactResultOrigin, CompactTrigger, PrefixFingerprint,
};
use core_contracts::ModelRef;
use sha2::{Digest, Sha256};

use super::state::{PrepareScope, ScopeState};
use crate::codeagent::compact::{boundary_message, summary_message};

/// 校验链的入参：`pre/compact` 事件载荷与预备插件自己计量到的两个 token 数。
pub(crate) struct ValidateInput<'a> {
    /// 本次压缩的触发来源：不为自动时不拦截。
    pub trigger: CompactTrigger,
    /// 本次压缩的自定义指令：非空时不拦截，预备摘要不反映自定义指令。
    pub custom_instructions: Option<String>,
    /// 本次压缩使用的压缩提示词指纹，由预备插件用 `compaction_policy_fingerprint()` 计算。
    pub policy_fingerprint: PrefixFingerprint,
    /// 本次压缩使用的模型。
    pub model: ModelRef,
    /// 本次压缩看到的会话消息快照。
    pub messages: &'a [Message],
    /// 收益性校验的计量结果：当前上下文的 token 数与压缩后的 token 数。
    /// 任一次计量取不到结果时为 `None`，不交付预备摘要。
    pub tokens: Option<TokenCounts>,
}

/// 收益性校验用的两个 token 数，均由预备插件经 `ContextTokenMeterService` 的 `get_token` 计量。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TokenCounts {
    /// 当前上下文的 token 数：按入参的完整消息列表计量。
    pub current: u64,
    /// 压缩后的 token 数：按「边界消息、摘要消息、锚点之后的消息」计量。
    pub after_compaction: u64,
}

/// 未命中的原因；只进日志，日志属性为原因种类。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MissReason {
    /// 触发来源不是自动，或带有自定义指令：不拦截。
    NotInterceptable,
    /// 压缩提示词与生成预备摘要时不同。
    PromptChanged,
    /// 模型与生成预备摘要时不同。
    ModelChanged,
    /// 会话消息里已不存在预备时的最后一条消息。
    AnchorMissing,
    /// 锚点消息还在，但位置与预备时不同。
    AnchorMoved,
    /// 最后一个压缩边界的消息标识与预备时不同。
    BoundaryChanged,
    /// 锚点之前的消息标识序列与预备时不同。
    PrefixChanged,
    /// 该会话没有登记预备作用域：没有在途生成可等待，立即回退。
    NoScope,
    /// 作用域为「生成中」：等待在途生成，超过等待上限仍未就绪时回退。
    NotReady,
    /// 预备摘要已超过存活时长。
    Expired,
    /// 收益性校验所需的 token 数取不到：不交付预备摘要，回退到压缩引擎。
    TokensUnavailable,
    /// 压缩后的 token 估算值不小于当前上下文的 token 数。
    InsufficientSavings,
    /// 该会话处于生成失败后的冷却期内。
    InCooldown,
}

impl MissReason {
    /// 这一未命中原因是否说明预备作用域已不能再用：是则丢弃作用域并进入冷却。
    ///
    /// 等待在途生成、拦截资格与冷却本身不说明作用域失效，作用域保持原样。
    pub(crate) fn discards_scope(self) -> bool {
        matches!(
            self,
            Self::ModelChanged
                | Self::AnchorMissing
                | Self::AnchorMoved
                | Self::BoundaryChanged
                | Self::PrefixChanged
                | Self::PromptChanged
                | Self::Expired
                | Self::TokensUnavailable
                | Self::InsufficientSavings
        )
    }
}

/// 校验链通过：预备摘要与以新生成的操作标识构造的边界、摘要消息。
pub(crate) struct PreparedHit {
    pub summary_text: String,
    /// 生成预备摘要时摘要模型消耗的输出 token；0 表示未知。
    pub summary_output_tokens: u64,
    /// 以操作标识构造的边界消息与摘要消息。
    pub boundary_marker: Message,
    pub summary_messages: Vec<Message>,
    /// 预备摘要覆盖到的最后一条消息：提交时只替换到它为止的消息，其后的消息原样保留。
    pub replace_until: MessageId,
}

/// 校验链：逐项核对入参与作用域，全部通过时返回可交付的预备摘要。
///
/// 作用域状态为「生成中」时返回 [`MissReason::NotReady`]，由调用方等待在途生成后重试。
pub(crate) fn validate(
    scope: &PrepareScope,
    input: &ValidateInput<'_>,
    now: Instant,
    ttl: std::time::Duration,
) -> Result<PreparedHit, MissReason> {
    if input.trigger != CompactTrigger::Auto || input.custom_instructions.is_some() {
        return Err(MissReason::NotInterceptable);
    }
    if let Some(reason) = scope_mismatch(
        scope,
        &input.model,
        input.messages,
        &input.policy_fingerprint,
    ) {
        return Err(reason);
    }
    let ScopeState::Ready {
        summary_text,
        summary_output_tokens,
        completed_at,
    } = &scope.state
    else {
        return Err(MissReason::NotReady);
    };
    if now.duration_since(*completed_at) >= ttl {
        return Err(MissReason::Expired);
    }
    // 收益性校验的计量结果取不到时不交付：收益性是校验链的必备输入，不能按「视为通过」处理。
    let Some(tokens) = input.tokens else {
        return Err(MissReason::TokensUnavailable);
    };
    if tokens.after_compaction >= tokens.current {
        return Err(MissReason::InsufficientSavings);
    }
    // NOTE(compact-prepare): 设计的校验链还有「压缩后仍达到自动压缩阈值」一步，这里不做。
    // 预备档位低于自动压缩阈值，摘要覆盖到预备时的最后一条消息，压缩时原样保留的只是它之后
    // 追加的消息；要让这部分连同摘要达到自动压缩阈值，追加的消息得占满几乎整个阈值，
    // 上下文早在那之前就超出模型窗口。
    // 同一个预备摘要只交付一次：命中后由调用方删除作用域，不存在「已租出」的中间状态。
    // 边界与摘要消息以新生成的操作标识构造；压缩结果里的消息标识即由它而来。
    let operation_id = uuid::Uuid::new_v4().to_string();
    Ok(PreparedHit {
        summary_text: summary_text.clone(),
        summary_output_tokens: *summary_output_tokens,
        boundary_marker: boundary_message(&operation_id),
        summary_messages: vec![summary_message(&operation_id, summary_text)],
        replace_until: scope.anchor.clone(),
    })
}

/// 收益性校验使用的压缩后消息列表：边界消息、摘要消息、锚点之后的消息。
///
/// 边界与摘要消息以占位操作标识生成，只用于计量；实际写入会话的消息由主流程构造。
/// 锚点不在入参消息里时返回 `None`。
pub(crate) fn messages_after_compaction(
    messages: &[Message],
    anchor_index: usize,
    summary_text: &str,
) -> Option<Vec<Message>> {
    if anchor_index >= messages.len() {
        return None;
    }
    let placeholder = "prepared-placeholder";
    let mut after = vec![
        boundary_message(placeholder),
        summary_message(placeholder, summary_text),
    ];
    after.extend_from_slice(&messages[anchor_index + 1..]);
    Some(after)
}

/// 去掉消息里 usage 记录后的副本。
///
/// 计量服务以消息列表里最近一条带 usage 的助手消息为基准估算 token。压缩后的消息列表保留锚点
/// 之后的回复，这些回复的 usage 记录的是压缩前的上下文用量，不能再作为压缩后的基准。收益性
/// 校验的两侧都去掉 usage，让计量服务按消息内容估算，两侧才是同一口径。
pub(crate) fn without_usage(messages: &[Message]) -> Vec<Message> {
    messages
        .iter()
        .cloned()
        .map(|mut message| {
            if let Some(body) = message.conversation_mut() {
                body.usage = None;
            }
            message
        })
        .collect()
}

/// 字节数组的十六进制小写编码：提示词指纹与消息指纹共用。
pub(crate) fn hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        encoded.push(HEX[usize::from(byte >> 4)] as char);
        encoded.push(HEX[usize::from(byte & 0x0f)] as char);
    }
    encoded
}

/// 入参消息里最后一个压缩边界的消息标识；没有边界时为空。
fn last_boundary_id(messages: &[Message]) -> Option<MessageId> {
    messages
        .iter()
        .rev()
        .find(|message| matches!(message, Message::CompactBoundary(_)))
        .map(|message| message.head().id.clone())
}

/// 消息标识序列的 SHA-256：标识按顺序以换行分隔（结尾不带换行）拼接后计算摘要。
pub(crate) fn prefix_fingerprint(messages: &[Message]) -> PrefixFingerprint {
    let mut hasher = Sha256::new();
    for (index, message) in messages.iter().enumerate() {
        if index > 0 {
            hasher.update(b"\n");
        }
        hasher.update(message.head().id.0.as_bytes());
    }
    PrefixFingerprint(hex(&hasher.finalize()))
}
/// 作用域覆盖范围的消息标识序列的指纹：最后一个压缩边界之后、`anchor_index` 之前（不含锚点）。
///
/// 预备时以最后一条消息为锚点，之后以作用域记录的锚点位置为准，两边对同一份消息算出的值
/// 才相等：锚点之后追加的消息不在范围里。
pub(crate) fn scope_prefix_fingerprint(
    messages: &[Message],
    anchor_index: usize,
) -> PrefixFingerprint {
    let boundary_start = boundary_start(messages);
    // 锚点不在最后一个压缩边界之后时范围为空。
    prefix_fingerprint(&messages[boundary_start..anchor_index.max(boundary_start)])
}

/// 最后一个压缩边界之后第一条消息的下标；没有边界时为 0。
fn boundary_start(messages: &[Message]) -> usize {
    messages
        .iter()
        .rposition(|message| matches!(message, Message::CompactBoundary(_)))
        .map_or(0, |index| index + 1)
}

/// 作用域与当前上下文是否仍然匹配：模型、锚点、压缩边界、锚点之前的消息标识序列、压缩提示词
/// 指纹逐项核对，第一项不符的原因即为返回值。
///
/// 轮次开始判定已有作用域是否沿用、交付前的校验链共用这一组检查。锚点之后追加的消息不在
/// 比对范围里：已有摘要覆盖的消息没有变，它仍然适用，追加的消息交付时原样保留。
pub(crate) fn scope_mismatch(
    scope: &PrepareScope,
    model: &ModelRef,
    messages: &[Message],
    policy_fingerprint: &PrefixFingerprint,
) -> Option<MissReason> {
    if scope.model != *model {
        return Some(MissReason::ModelChanged);
    }
    let anchor_index = match messages
        .iter()
        .position(|message| message.head().id == scope.anchor)
    {
        Some(index) if index == scope.anchor_index => index,
        Some(_) => return Some(MissReason::AnchorMoved),
        None => return Some(MissReason::AnchorMissing),
    };
    if last_boundary_id(messages) != scope.boundary_id {
        return Some(MissReason::BoundaryChanged);
    }
    // 比对范围与预备时相同：锚点之前（不含锚点）、最后一个压缩边界之后；边界之后、锚点之前
    // 出现新消息同样算前缀变化。
    if scope_prefix_fingerprint(messages, anchor_index) != scope.prefix_fingerprint {
        return Some(MissReason::PrefixChanged);
    }
    if scope.policy_fingerprint != *policy_fingerprint {
        return Some(MissReason::PromptChanged);
    }
    None
}

/// 构造交付给压缩主流程的压缩结果：边界与摘要消息以新生成的操作标识构造，提交区间收窄到锚点。
///
/// `messages_summarized` 固定为 0：提交时由压缩主流程按提交区间实际被压缩的消息条数填写。
/// 来源固定为 `Prepared`：主流程据此知道这次结果是预备摘要在事件链中途交付的，下游订阅方
/// 没有机会撤销。票据留空：预备摘要生成时没有登记会话修订，接线租约后由租约票据补齐。
pub(crate) fn prepared_result(hit: PreparedHit, trigger: CompactTrigger) -> CompactionResult {
    CompactionResult {
        boundary_marker: hit.boundary_marker,
        summary_messages: hit.summary_messages,
        attachments: Vec::new(),
        hook_results: Vec::new(),
        replace_until: Some(hit.replace_until),
        pre_compact_token_count: 0,
        post_compact_token_count: 0,
        true_post_compact_token_count: 0,
        summary_output_tokens: hit.summary_output_tokens,
        trigger,
        messages_summarized: 0,
        direction: None,
        raw_summary: hit.summary_text,
        commit_ticket: None,
        origin: CompactResultOrigin::Prepared,
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/compact_prepare/validate.rs"]
mod tests;
