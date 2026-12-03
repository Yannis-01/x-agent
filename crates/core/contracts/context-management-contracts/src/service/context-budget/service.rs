//! context-budget 的 Cordis 服务声明。

use cordis_rs::Service;

pub struct ContextBudgetService;

impl Service for ContextBudgetService {
    const NAME: &'static str = "codeagent.context.budget";
}
