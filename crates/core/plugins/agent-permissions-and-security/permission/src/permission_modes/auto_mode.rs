//! auto 模式：规则为询问时调用分类器判断；分类器不可用时只读操作放行、写操作拒绝。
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
/// 插件挂载了模型服务时，默认使用 `ModelAutoClassifier`；没有分类器时按“不可用”处理。
pub trait AutoClassifier: Send + Sync {
    /// 判断本次调用是否安全。
    fn classify<'a>(&'a self, eval: &'a Evaluation) -> PermissionFuture<'a, AutoClassify>;
}

/// 连续被分类器拒绝多少次后改为询问用户。
const MAX_CONSECUTIVE_DENIALS: u32 = 3;
/// 累计被分类器拒绝多少次后改为询问用户。
const MAX_TOTAL_DENIALS: u32 = 20;

/// auto 模式。
pub struct AutoMode {
    classifier: Option<Arc<dyn AutoClassifier>>,
    // TODO(拒绝计数存放位置)：设计稿要求把计数保存在会话权限记录的模式状态里；
    // 模式判断接口目前只返回判断结果，暂时按会话 ID 保存在模式对象里，进程重启后清零。
    denials: Mutex<BTreeMap<String, (u32, u32)>>,
}

impl AutoMode {
    /// 使用可选的分类器创建 auto 模式。
    pub fn new(classifier: Option<Arc<dyn AutoClassifier>>) -> Self {
        Self {
            classifier,
            denials: Mutex::new(BTreeMap::new()),
        }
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
            let Some(classifier) = &self.classifier else {
                return Ok(if is_read_only(eval) {
                    mode_vote(
                        DecisionVote::Allow,
                        "auto mode classifier unavailable: read-only operation allowed",
                    )
                } else {
                    mode_vote(
                        DecisionVote::Deny,
                        "auto mode classifier unavailable: write operation denied",
                    )
                });
            };
            match classifier.classify(eval).await? {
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
