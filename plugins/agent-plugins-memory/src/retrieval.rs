//! 内置或自定义记忆插件共同发布的只读检索契约。

use crate::{MemoryCandidate, MemoryError, MemorySearchLimits, SqliteMemory};
use agent_contracts::CallContext;
use std::time::Instant;

/// 可信内建检索实现。结果须按主体、工作区及当前会话过滤，并遵守候选数量与摘要字节限制。
pub trait MemoryRetrieval: Send + Sync + 'static {
    fn search(
        &self,
        context: &CallContext,
        query: &str,
        limits: MemorySearchLimits,
    ) -> Result<Vec<MemoryCandidate>, MemoryError>;
}

impl MemoryRetrieval for SqliteMemory {
    fn search(
        &self,
        context: &CallContext,
        query: &str,
        limits: MemorySearchLimits,
    ) -> Result<Vec<MemoryCandidate>, MemoryError> {
        SqliteMemory::search(self, context, query, limits)
    }
}

pub(super) fn scope_ids(context: &CallContext) -> Result<(&str, &str), MemoryError> {
    check_active(context)?;
    let owner = context.subject_id.as_str();
    let workspace = context
        .workspace_id
        .as_ref()
        .map(|id| id.as_str())
        .filter(|value| !value.trim().is_empty())
        .ok_or(MemoryError::MissingScope)?;
    if owner.trim().is_empty() {
        return Err(MemoryError::MissingScope);
    }
    Ok((owner, workspace))
}

pub(super) fn check_active(context: &CallContext) -> Result<(), MemoryError> {
    if context.is_cancelled() {
        return Err(MemoryError::Cancelled);
    }
    if Instant::now() >= context.deadline {
        return Err(MemoryError::DeadlineExceeded);
    }
    Ok(())
}
