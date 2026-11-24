//! 内置或自定义记忆插件共同发布的只读检索契约。

use crate::{MemoryCandidate, MemoryError, MemorySearchLimits, SqliteMemory};
use agent_contracts::CallContext;
use cordis_kernel::{ApplyContext, EffectHandle, GenerationCancellation, ResourceError, Service};
use std::{sync::Arc, time::Instant};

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

/// 调度器查找同一服务类型即可使用已装配的检索实现。
pub struct MemoryService {
    retrieval: Box<dyn MemoryRetrieval>,
    generation: GenerationCancellation,
}

impl Service for MemoryService {
    const NAME: &'static str = "codeagent.memory.retrieval";
}

impl MemoryService {
    pub fn publish(
        context: &ApplyContext,
        retrieval: impl MemoryRetrieval,
    ) -> Result<EffectHandle, ResourceError> {
        context.provide(Arc::new(Self {
            retrieval: Box::new(retrieval),
            generation: context.cancellation(),
        }))
    }

    fn require_active(&self) -> Result<(), MemoryError> {
        if self.generation.is_cancelled() {
            return Err(MemoryError::Unavailable);
        }
        Ok(())
    }
}

impl MemoryRetrieval for MemoryService {
    fn search(
        &self,
        context: &CallContext,
        query: &str,
        limits: MemorySearchLimits,
    ) -> Result<Vec<MemoryCandidate>, MemoryError> {
        self.require_active()?;
        scope_ids(context)?;
        let candidates = self.retrieval.search(context, query, limits);
        // 查询跨过退役或调用取消时，不再向模型传递已失效的结果。
        self.require_active()?;
        check_active(context)?;
        candidates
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
