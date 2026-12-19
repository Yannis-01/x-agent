//! compact-prepare 的状态：预备摘要的状态机、每会话作用域与失败冷却。

use std::collections::HashMap;
use std::time::Instant;

use std::time::Duration;

use context_management_contracts::session::MessageId;
use context_management_contracts::session_management::compact::compact_prepare::PrefixFingerprint;
use context_management_contracts::session_management::compact::{CompactError, CompactSummary};
use core_contracts::{CancellationToken, ModelRef, SessionId};

/// 预备作用域的状态。
#[derive(Clone, Debug)]
pub(crate) enum ScopeState {
    /// 后台生成进行中。
    Generating,
    /// 摘要已生成，可以交付。
    Ready {
        summary_text: String,
        summary_output_tokens: u64,
        completed_at: Instant,
    },
}

/// 一个会话的预备作用域：记录生成时的作用域信息与当前状态。
#[derive(Clone, Debug)]
pub(crate) struct PrepareScope {
    pub state: ScopeState,
    /// 自最后一个压缩边界起、锚点之前的消息标识序列的指纹（不含锚点）。
    pub prefix_fingerprint: PrefixFingerprint,
    /// 生成摘要时使用的压缩提示词指纹。
    pub policy_fingerprint: PrefixFingerprint,
    /// 生成摘要时使用的模型。
    pub model: ModelRef,
    /// 预备时的最后一条消息，交付时须仍在会话消息里。
    pub anchor: MessageId,
    /// 预备时锚点在会话消息里的下标，交付时位置须相同。
    pub anchor_index: usize,
    /// 预备时最后一个压缩边界的消息标识；当时没有边界时为空。
    pub boundary_id: Option<MessageId>,
    pub created_at: Instant,
    /// 生成代次：后台任务结束时与它比对，代次不一致的结果被丢弃。
    pub generation: u64,
    /// 在途生成的取消令牌：作用域失效时取消生成。
    pub cancellation: CancellationToken,
}

/// 以 `SessionId` 键控的预备作用域表，附带每会话的失败冷却截止时间。
#[derive(Clone, Debug, Default)]
pub(crate) struct PrepareStore {
    scopes: HashMap<SessionId, PrepareScope>,
    cooldowns: HashMap<SessionId, Instant>,
}

impl PrepareStore {
    /// 登记或替换该会话的预备作用域。
    pub(crate) fn insert(&mut self, session_id: SessionId, scope: PrepareScope) {
        self.scopes.insert(session_id, scope);
    }

    /// 读取该会话的预备作用域。
    pub(crate) fn scope(&self, session_id: &SessionId) -> Option<&PrepareScope> {
        self.scopes.get(session_id)
    }

    /// 删除该会话的预备作用域与冷却记录，返回被删除的作用域（含在途生成的取消令牌）。
    pub(crate) fn remove(&mut self, session_id: &SessionId) -> Option<PrepareScope> {
        self.cooldowns.remove(session_id);
        self.scopes.remove(session_id)
    }

    /// 丢弃该会话的预备作用域并进入长度为 `cooldown` 的生成冷却，返回被丢弃的作用域。
    ///
    /// 作用域不再适用（模型、压缩提示词、锚点或压缩边界变了，摘要过期或收益不足）、压缩
    /// 完成都会走到这里。冷却期内不预生成也不交付；冷却结束后由下一次轮次开始重新检测，
    /// 条件满足时重新生成。
    pub(crate) fn discard(
        &mut self,
        session_id: &SessionId,
        cooldown: Duration,
        now: Instant,
    ) -> Option<PrepareScope> {
        self.start_cooldown(session_id, cooldown, now);
        self.scopes.remove(session_id)
    }

    /// 让该会话从 `now` 起进入长度为 `cooldown` 的生成冷却。
    fn start_cooldown(&mut self, session_id: &SessionId, cooldown: Duration, now: Instant) {
        self.cooldowns.insert(session_id.clone(), now + cooldown);
    }

    /// 当前跟踪的作用域数量。
    pub(crate) fn len(&self) -> usize {
        self.scopes.len()
    }

    /// 淘汰最早创建的作用域，使作用域数量不超过 `max_scopes`。
    pub(crate) fn evict_oldest(&mut self, max_scopes: usize) -> Option<PrepareScope> {
        if self.len() <= max_scopes {
            return None;
        }
        let oldest = self
            .scopes
            .iter()
            .min_by_key(|(_, scope)| scope.created_at)
            .map(|(session_id, _)| session_id.clone())?;
        self.remove(&oldest)
    }

    /// 该会话的失败冷却截止时间；供单元测试观察冷却是否被记录。
    #[cfg(test)]
    pub(crate) fn cooldown_until(&self, session_id: &SessionId) -> Option<Instant> {
        self.cooldowns.get(session_id).copied()
    }

    /// 该会话在 `now` 时刻是否处于失败冷却期内。
    pub(crate) fn in_cooldown(&self, session_id: &SessionId, now: Instant) -> bool {
        self.cooldowns
            .get(session_id)
            .is_some_and(|until| now < *until)
    }

    /// 记录一次后台生成的结果：代次一致时写入结果，失败进入冷却，`Aborted` 不进入冷却。
    ///
    /// `cooldown` 为生成失败后的冷却时长。返回 `true` 表示结果已生效；代次不一致或作用域
    /// 已不存在时丢弃结果并返回 `false`。
    pub(crate) fn record_generation_outcome(
        &mut self,
        session_id: &SessionId,
        generation: u64,
        outcome: Result<CompactSummary, CompactError>,
        cooldown: Duration,
    ) -> bool {
        let Some(scope) = self.scopes.get_mut(session_id) else {
            return false;
        };
        if scope.generation != generation {
            return false;
        }
        match outcome {
            Ok(summary) => {
                scope.state = ScopeState::Ready {
                    summary_text: summary.text,
                    summary_output_tokens: summary.output_tokens,
                    completed_at: Instant::now(),
                };
            }
            Err(CompactError::Aborted) => {
                // 中止不进入冷却；作用域回到未就绪，等待下一次轮次开始重新预生成。
                self.scopes.remove(session_id);
            }
            Err(_) => {
                self.start_cooldown(session_id, cooldown, Instant::now());
                self.scopes.remove(session_id);
            }
        }
        true
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/compact_prepare/state.rs"]
mod tests;
