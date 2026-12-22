//! 一次父会话回退覆盖到的子会话范围：只做「谁在锚点之后派发」的判定，不做任何写入。
//!
//! 用途是让回退编排把被截断窗口里跑出来的子会话产出也算进同一次回退：子代理跑在独立会话里，
//! 自己不会回退消息，父会话截断到锚点后，它们改过的文件必须跟着撤销，否则工作区会留下
//! 「上文已消失、文件已改」的脏状态。
//!
//! - 判定依据是子代理任务的 `created_at`：只有派发时刻不早于锚点消息时间戳的记录才在范围内；
//!   锚点时间戳缺失或解析不了时返回空范围，记 debug 日志，不当作回退失败；
//! - 递归：一个子会话自己也可能派发过子代理，按同样的判定继续向下收集，深度上限
//!   [`MAX_SCOPE_DEPTH`] 兜住环与病态嵌套；
//! - fail-soft：子代理端口缺席时整段空操作（报文一次 debug）；`list_subagents` 失败只 warn。

use std::sync::Arc;

use chrono::{DateTime, Utc};
use context_management_contracts::SessionId;
use subagent_contracts::SubagentService;

/// 日志 target：与回退编排同一个 target，便于按一次回退串起来看。
const LOG_TARGET: &str = "codeagent_session_revert";

/// 递归收集的最大深度（含根会话的第一层子代理）。
///
/// 深度 0 是父会话直接派发的子代理；超过上限的分支只 warn 后停止下降。
/// 上限用来兜住「子代理再派子代理」的环与病态嵌套，不是业务限制。
pub const MAX_SCOPE_DEPTH: usize = 8_usize;

/// 子代理范围判定器：只持有子代理端口，缺席时整段空操作。
#[derive(Clone, Default)]
pub struct SubagentScope {
    /// 子代理端口：`list_subagents` 是判定「谁在锚点之后派发」的唯一依据。
    coordination: Option<Arc<SubagentService>>,
}

impl SubagentScope {
    /// 端口缺席的空装配：回退编排在缺依赖时按它降级。
    pub fn new() -> Self {
        Self::default()
    }

    /// 装入子代理端口；未装入时范围恒为空。
    pub fn with_coordination(mut self, coordination: Arc<SubagentService>) -> Self {
        self.coordination = Some(coordination);
        self
    }

    /// 列出锚点之后派发的子会话（递归，深度上限内）。
    ///
    /// `anchor_timestamp` 是回退锚点消息的 `timestamp`（ISO8601 / RFC3339）。空串或解析失败时
    /// 返回空列表：没有可信的锚点就去猜，会把更早派发的子代理也算进这次回退。
    ///
    /// 子代理端口缺席时返回空列表；`list_subagents` 失败只 warn 并跳过该分支。
    pub async fn children_after_anchor(
        &self,
        session_id: &SessionId,
        anchor_timestamp: Option<&str>,
    ) -> Vec<ChildSession> {
        let Some(coordination) = self.coordination.as_ref() else {
            agent_telemetry::event!(
                Debug,
                "session_revert_subagent_scope_skipped",
                session_id = session_id.as_str(),
            );
            tracing::debug!(
                target: LOG_TARGET,
                session_id = session_id.as_str(),
                "session_revert_subagent_scope_skipped"
            );
            return Vec::new();
        };
        let Some(anchor_at) = anchor_instant(anchor_timestamp) else {
            return Vec::new();
        };
        let mut children = Vec::new();
        // 广度优先：`(父会话, 深度)`。深度上限在入队前检查，超限分支只 warn。
        let mut pending = vec![(session_id.clone(), 0_usize)];
        while let Some((parent, depth)) = pending.pop() {
            let tasks = match coordination.subagent.list_subagents(&parent).await {
                Ok(tasks) => tasks,
                Err(error) => {
                    agent_telemetry::event!(
                        Warn,
                        "session_revert_subagent_list_failed",
                        session_id = parent.as_str(),
                    );
                    tracing::warn!(
                        target: LOG_TARGET,
                        session_id = parent.as_str(),
                        depth,
                        error_code = error.code(),
                        "session_revert_subagent_list_failed"
                    );
                    continue;
                }
            };
            // 早于锚点派发的子代理不受这次回退影响：它们的上文还在。
            for task in tasks.iter().filter(|task| task.created_at >= anchor_at) {
                let child = SessionId::new(task.agent_id.as_str());
                children.push(ChildSession {
                    session_id: child.clone(),
                    depth,
                });
                if depth + 1_usize < MAX_SCOPE_DEPTH {
                    pending.push((child, depth + 1_usize));
                } else {
                    agent_telemetry::event!(
                        Warn,
                        "session_revert_subagent_scope_depth_exceeded",
                        session_id = child.as_str(),
                    );
                    tracing::warn!(
                        target: LOG_TARGET,
                        session_id = child.as_str(),
                        depth = depth + 1_usize,
                        limit = MAX_SCOPE_DEPTH,
                        "session_revert_subagent_scope_depth_exceeded"
                    );
                }
            }
        }
        children
    }
}

/// 一次回退覆盖到的一个子会话：标识与它相对根会话的派发深度。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChildSession {
    /// 子会话标识（等于子代理标识）。
    pub session_id: SessionId,
    /// 相对根会话的派发深度：0 是根会话直接派发的子代理。
    pub depth: usize,
}

/// 把锚点时间戳解析成 UTC 时刻；空串与格式不符都返回 `None`，并各记一条 debug 日志。
fn anchor_instant(timestamp: Option<&str>) -> Option<DateTime<Utc>> {
    let Some(timestamp) = timestamp else {
        agent_telemetry::event!(Debug, "session_revert_subagent_scope_anchor_missing");
        tracing::debug!(
            target: LOG_TARGET,
            "session_revert_subagent_scope_anchor_missing"
        );
        return None;
    };
    if timestamp.is_empty() {
        agent_telemetry::event!(Debug, "session_revert_subagent_scope_anchor_missing");
        tracing::debug!(
            target: LOG_TARGET,
            "session_revert_subagent_scope_anchor_missing"
        );
        return None;
    }
    match DateTime::parse_from_rfc3339(timestamp) {
        Ok(anchor_at) => Some(anchor_at.with_timezone(&Utc)),
        Err(_) => {
            agent_telemetry::event!(Debug, "session_revert_subagent_scope_anchor_unparsable");
            tracing::debug!(
                target: LOG_TARGET,
                "session_revert_subagent_scope_anchor_unparsable"
            );
            None
        }
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/session_revert/tests.rs"]
mod tests;
