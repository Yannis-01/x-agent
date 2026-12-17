//! `session-revert` 子代理范围的替身：只提供子代理端口（`Subagent`）。
//!
//! 替身按父会话预置任务记录，只实现 `list_subagents`；其余方法统一返回
//! `SubagentError::Internal`——业务路径不会调到它们，调到即是缺陷。

#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Utc};
use context_management_contracts::SessionId;
use core_contracts::AgentId;
use subagent_contracts::subagent::{
    BoxFuture, CallerContext, DispatchInput, DispatchResult, RecoveryCandidate,
    RecoveryPipelineResult, ResumeResult, Subagent, SubagentMessageResult, SubagentResult,
    SubagentTask, TerminateResult,
};
use subagent_contracts::{SubagentError, SubagentService};

/// 替身不支持的方法统一报内部错误：业务路径调到它们是缺陷，不能静默成功。
fn unsupported() -> SubagentError {
    SubagentError::Internal {
        detail: "fake subagent port only implements list_subagents".to_owned(),
    }
}

/// 子代理端口替身：按父会话保存任务记录，`list_subagents` 返回它们。
#[derive(Clone, Default)]
pub struct FakeSubagent {
    tasks: Arc<Mutex<HashMap<SessionId, Vec<SubagentTask>>>>,
    calls: Arc<AtomicUsize>,
}

impl FakeSubagent {
    pub fn new() -> Self {
        Self::default()
    }

    /// 预置一条「`parent` 在 `created_at` 派发了子会话 `child`」的记录。
    pub fn with_task(&self, parent: &SessionId, child: &str, created_at: DateTime<Utc>) {
        let task = SubagentTask {
            submission_id: None,
            agent_id: AgentId::from(child),
            parent_agent_id: None,
            parent_session_id: parent.clone(),
            agent_type: None,
            description: "fake subagent".to_owned(),
            form: subagent_contracts::subagent::SubagentForm::Background,
            status: subagent_contracts::subagent::SubagentStatus::Completed,
            created_at,
            updated_at: created_at,
            terminal_at: None,
        };
        self.tasks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entry(parent.clone())
            .or_default()
            .push(task);
    }

    /// `list_subagents` 的调用次数：用来断言端口缺席时根本没有去枚举。
    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl Subagent for FakeSubagent {
    fn dispatch<'a>(
        &'a self,
        _input: DispatchInput,
        _caller: CallerContext,
    ) -> BoxFuture<'a, Result<DispatchResult, SubagentError>> {
        Box::pin(async { Err(unsupported()) })
    }

    fn terminate<'a>(
        &'a self,
        _caller: &'a CallerContext,
        _agent_id: &'a AgentId,
    ) -> BoxFuture<'a, Result<TerminateResult, SubagentError>> {
        Box::pin(async { Err(unsupported()) })
    }

    fn send_message<'a>(
        &'a self,
        _parent_session: &'a SessionId,
        _agent_id: &'a AgentId,
        _message: &'a str,
    ) -> BoxFuture<'a, Result<SubagentMessageResult, SubagentError>> {
        Box::pin(async { Err(unsupported()) })
    }

    fn resume_stopped<'a>(
        &'a self,
        _parent_session: &'a SessionId,
        _agent_id: &'a AgentId,
        _message: &'a str,
    ) -> BoxFuture<'a, Result<ResumeResult, SubagentError>> {
        Box::pin(async { Err(unsupported()) })
    }

    fn query_recovery_candidates<'a>(
        &'a self,
        _parent_session: &'a SessionId,
    ) -> BoxFuture<'a, Result<Vec<RecoveryCandidate>, SubagentError>> {
        Box::pin(async { Err(unsupported()) })
    }

    fn batch_recover<'a>(
        &'a self,
        _parent_session: &'a SessionId,
        _agent_ids: &'a [AgentId],
    ) -> BoxFuture<'a, Result<RecoveryPipelineResult, SubagentError>> {
        Box::pin(async { Err(unsupported()) })
    }

    fn get_subagent_result<'a>(
        &'a self,
        _parent_session: &'a SessionId,
        _agent_id: &'a AgentId,
    ) -> BoxFuture<'a, Result<SubagentResult, SubagentError>> {
        Box::pin(async { Err(unsupported()) })
    }

    fn wait_subagents<'a>(
        &'a self,
        _parent_session: &'a SessionId,
        _agent_ids: &'a [AgentId],
        _timeout: Option<std::time::Duration>,
    ) -> BoxFuture<'a, Result<Vec<SubagentResult>, SubagentError>> {
        Box::pin(async { Err(unsupported()) })
    }

    fn list_subagents<'a>(
        &'a self,
        parent_session: &'a SessionId,
    ) -> BoxFuture<'a, Result<Vec<SubagentTask>, SubagentError>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let tasks = self
            .tasks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(parent_session)
            .cloned()
            .unwrap_or_default();
        Box::pin(async move { Ok(tasks) })
    }
}

/// 把子代理替身装配成 `SubagentService`。
pub fn coordination(fake: &Arc<FakeSubagent>) -> Arc<SubagentService> {
    Arc::new(SubagentService {
        subagent: Arc::new((**fake).clone()),
    })
}
