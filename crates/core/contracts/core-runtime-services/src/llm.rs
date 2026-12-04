//! Cordis 推理入口。调用身份及工作区授权由可信宿主提供。

use cordis_rs::Service;
use core_contracts::{CallContext, ModelRouteScope};
use model_access_contracts::inference::{CoreError, LlmRuntimeApi};

pub trait LlmRuntimeBinder: Send + Sync + 'static {
    fn bind<'a>(
        &'a self,
        context: CallContext,
        routes: Option<&'a ModelRouteScope>,
    ) -> Result<Box<dyn LlmRuntimeApi + 'a>, CoreError>;
}

pub struct LlmRuntimeService(Box<dyn LlmRuntimeBinder>);

impl LlmRuntimeService {
    pub fn new(binder: impl LlmRuntimeBinder) -> Self {
        Self(Box::new(binder))
    }

    /// 绑定已授权的调用上下文。传入工作区时须提供与主体、工作区一致的模型可见范围。
    /// 已接纳的 Core Turn 由调度器直接提供经核验的本轮运行时。
    pub fn bind<'a>(
        &'a self,
        context: CallContext,
        routes: Option<&'a ModelRouteScope>,
    ) -> Result<Box<dyn LlmRuntimeApi + 'a>, CoreError> {
        self.0.bind(context, routes)
    }
}

impl Service for LlmRuntimeService {
    const NAME: &'static str = "codeagent.model.inference";
}
