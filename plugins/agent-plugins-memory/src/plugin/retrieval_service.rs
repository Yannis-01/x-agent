//! 将记忆检索端口发布为 Cordis Service，并校验运行代次。

use crate::{
    MemoryCandidate, MemoryError, MemoryRetrieval, MemorySearchLimits,
    retrieval::{check_active, scope_ids},
};
use agent_contracts::CallContext;
use cordis_kernel::{ApplyContext, EffectHandle, GenerationCancellation, ResourceError, Service};
use std::sync::Arc;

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
