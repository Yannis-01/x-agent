//! auto 模式：规则为询问时调用分类器判断；分类器不可用时只读操作放行，
//! 写操作在交互场景转人工确认、在非交互场景拒绝。
//! 目录范围检查不改写分类器的结论。
//! auto 模式下危险的允许规则由规则判断暂时停用；分类器拒绝达到阈值后改为询问用户。
use super::*;
use crate::contracts::permission::*;
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

/// 分类器的判断结果。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AutoClassify {
    /// 操作安全，可以放行。
    Allow,
    /// 操作不安全，拒绝。
    Deny,
    /// 无法确定，交给用户确认。
    Ask,
}

/// auto 模式使用的分类器。
/// 插件挂载了模型服务时，默认使用 `ModelAutoClassifier`；没有分类器或调用失败时按“不可用”处理。
pub trait AutoClassifier: Send + Sync {
    /// 判断本次调用是否安全。
    fn classify<'a>(&'a self, eval: &'a Evaluation) -> PermissionFuture<'a, AutoClassify>;
}

/// 连续被分类器拒绝多少次后改为询问用户。
const MAX_CONSECUTIVE_DENIALS: u32 = 3;
/// 累计被分类器拒绝多少次后改为询问用户。
const MAX_TOTAL_DENIALS: u32 = 20;

/// 分类器不可用时只读操作放行的理由。
pub const CLASSIFIER_UNAVAILABLE_READ_ONLY: &str =
    "auto mode classifier unavailable: read-only operation allowed";
/// 分类器不可用时写操作转人工确认的理由。
pub const CLASSIFIER_UNAVAILABLE_ASK: &str =
    "auto mode classifier unavailable: asking the user instead";
/// 分类器不可用时写操作被拒绝的理由。
pub const CLASSIFIER_UNAVAILABLE_DENY: &str =
    "auto mode classifier unavailable: write operation denied";

/// auto 模式。
pub struct AutoMode {
    classifier: Option<Arc<dyn AutoClassifier>>,
    // 交互式启动时，分类器不可用的写操作交给用户确认；非交互启动时直接拒绝。
    interactive: bool,
    // TODO(拒绝计数存放位置)：设计稿要求把计数保存在会话权限记录的模式状态里；
    // 模式判断接口目前只返回判断结果，暂时按会话 ID 保存在模式对象里，进程重启后清零。
    denials: Mutex<BTreeMap<String, (u32, u32)>>,
}

impl AutoMode {
    /// 使用可选的分类器创建 auto 模式。
    pub fn new(classifier: Option<Arc<dyn AutoClassifier>>) -> Self {
        Self {
            classifier,
            interactive: true,
            denials: Mutex::new(BTreeMap::new()),
        }
    }

    /// 设置启动方式；非交互启动时分类器不可用的写操作直接拒绝。
    pub fn with_interactive(mut self, interactive: bool) -> Self {
        self.interactive = interactive;
        self
    }

    /// 分类器不可用时的结论：只读操作放行；写操作在交互场景交给用户确认，否则拒绝。
    /// 拒绝和转人工确认都计入拒绝计数，避免分类器持续故障时被反复调用。
    fn unavailable(&self, eval: &Evaluation) -> Result<VoteWithReason, PermissionError> {
        if is_read_only(eval) {
            return Ok(mode_vote(
                DecisionVote::Allow,
                CLASSIFIER_UNAVAILABLE_READ_ONLY,
            ));
        }
        let (consecutive, total) = self.record_denial(&eval.session.session_id)?;
        if consecutive >= MAX_CONSECUTIVE_DENIALS || total >= MAX_TOTAL_DENIALS {
            return Ok(mode_vote(
                DecisionVote::Ask,
                "auto mode denial limit reached: asking the user instead, stop retrying",
            ));
        }
        if self.interactive {
            return Ok(mode_vote(DecisionVote::Ask, CLASSIFIER_UNAVAILABLE_ASK));
        }
        Ok(mode_vote(DecisionVote::Deny, CLASSIFIER_UNAVAILABLE_DENY))
    }

    fn reset_consecutive(&self, session_id: &str) {
        if let Ok(mut denials) = self.denials.lock()
            && let Some(entry) = denials.get_mut(session_id)
        {
            entry.0 = 0;
        }
    }

    fn record_denial(&self, session_id: &str) -> Result<(u32, u32), PermissionError> {
        let mut denials = self
            .denials
            .lock()
            .map_err(|_| PermissionError::StoreFailure("auto mode denial state poisoned".into()))?;
        let entry = denials.entry(session_id.to_owned()).or_insert((0, 0));
        entry.0 = entry.0.saturating_add(1);
        entry.1 = entry.1.saturating_add(1);
        Ok(*entry)
    }
}

impl PermissionMode for AutoMode {
    fn descriptor(&self) -> ModeDescriptor {
        builtin_descriptor(AUTO_MODE_ID)
    }
    fn is_available<'a>(&'a self, session: &'a SessionSnapshot) -> PermissionFuture<'a, bool> {
        always_available(session)
    }
    fn confines_to_working_directories(&self) -> bool {
        // auto 模式由分类器判断操作是否安全，目录范围检查不改写分类器的结论。
        false
    }

    fn evaluate_permission_mode<'a>(
        &'a self,
        eval: &'a Evaluation,
    ) -> PermissionFuture<'a, VoteWithReason> {
        Box::pin(async move {
            if eval.rule_outcome != DecisionVote::Ask {
                return Ok(mode_vote(
                    eval.rule_outcome,
                    "auto mode keeps the rule result",
                ));
            }
            let verdict = match &self.classifier {
                None => return self.unavailable(eval),
                Some(classifier) => match classifier.classify(eval).await {
                    Ok(verdict) => verdict,
                    // 分类器调用失败与没有分类器走同一个降级分支。
                    Err(_) => return self.unavailable(eval),
                },
            };
            match verdict {
                AutoClassify::Allow => {
                    self.reset_consecutive(&eval.session.session_id);
                    Ok(mode_vote(
                        DecisionVote::Allow,
                        "auto mode classifier allowed the operation",
                    ))
                }
                AutoClassify::Ask => {
                    self.reset_consecutive(&eval.session.session_id);
                    Ok(mode_vote(
                        DecisionVote::Ask,
                        "auto mode classifier asked for confirmation",
                    ))
                }
                AutoClassify::Deny => {
                    let (consecutive, total) = self.record_denial(&eval.session.session_id)?;
                    if consecutive >= MAX_CONSECUTIVE_DENIALS || total >= MAX_TOTAL_DENIALS {
                        return Ok(mode_vote(
                            DecisionVote::Ask,
                            "auto mode denial limit reached: asking the user instead, stop retrying",
                        ));
                    }
                    Ok(mode_vote(
                        DecisionVote::Deny,
                        "auto mode classifier denied the operation",
                    ))
                }
            }
        })
    }

    // 危险允许规则的停用由规则判断按当前模式处理，进入和退出时不需要保存额外状态。
    fn on_enter<'a>(
        &'a self,
        transition: &'a ModeTransition,
        state: Value,
    ) -> PermissionFuture<'a, Value> {
        keep_state(transition, state)
    }
    fn on_exit<'a>(
        &'a self,
        transition: &'a ModeTransition,
        state: Value,
    ) -> PermissionFuture<'a, Value> {
        keep_state(transition, state)
    }
}
