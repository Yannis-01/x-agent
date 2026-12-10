//! compact-prepare 的状态：预备摘要的状态机、每会话作用域与失败冷却。

use std::collections::HashMap;
use std::time::Instant;

use std::time::Duration;

use context_management_contracts::session::MessageId;
use context_management_contracts::session_management::compact::CompactError;
use context_management_contracts::session_management::compact::compact_prepare::PrefixFingerprint;
use core_contracts::{CancellationToken, ModelRef, SessionId};

/// 预备作用域的状态。
#[derive(Clone, Debug)]
pub(crate) enum ScopeState {
    /// 后台生成进行中。
    Generating,
    /// 摘要已生成，可以交付。
    Ready {
        summary_text: String,
        completed_at: Instant,
    },
}

/// 一个会话的预备作用域：记录生成时的作用域信息与当前状态。
#[derive(Clone, Debug)]
pub(crate) struct PrepareScope {
    pub state: ScopeState,
    /// 自最后一个压缩边界起的消息标识序列的指纹（含锚点）。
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

    /// 可变地读取该会话的预备作用域。
    pub(crate) fn scope_mut(&mut self, session_id: &SessionId) -> Option<&mut PrepareScope> {
        self.scopes.get_mut(session_id)
    }

    /// 作用域的代次仍为 `generation` 时删除它；代次不同（已被替换）或作用域不存在时不做任何事。
    ///
    /// 供「登记后才解析模型」的回调在解析失败时撤销自己的登记，不误删其他回调登记的作用域。
    pub(crate) fn remove_if_generation(&mut self, session_id: &SessionId, generation: u64) -> bool {
        if self
            .scopes
            .get(session_id)
            .is_some_and(|scope| scope.generation == generation)
        {
            self.scopes.remove(session_id);
            return true;
        }
        false
    }

    /// 删除该会话的预备作用域与冷却记录，返回被删除的作用域（含在途生成的取消令牌）。
    pub(crate) fn remove(&mut self, session_id: &SessionId) -> Option<PrepareScope> {
        self.cooldowns.remove(session_id);
        self.scopes.remove(session_id)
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
        outcome: Result<String, CompactError>,
        cooldown: Duration,
    ) -> bool {
        let Some(scope) = self.scopes.get_mut(session_id) else {
            return false;
        };
        if scope.generation != generation {
            return false;
        }
        match outcome {
            Ok(summary_text) => {
                scope.state = ScopeState::Ready {
                    summary_text,
                    completed_at: Instant::now(),
                };
            }
            Err(CompactError::Aborted) => {
                // 中止不进入冷却；作用域回到未就绪，等待下一次轮次开始重新预生成。
                self.scopes.remove(session_id);
            }
            Err(_) => {
                self.cooldowns
                    .insert(session_id.clone(), Instant::now() + cooldown);
                self.scopes.remove(session_id);
            }
        }
        true
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/compact_prepare/state.rs"]
mod tests;
