//! context-history-prune 的 Cordis 服务声明。

use crate::context::context_history_prune::HistoryPruneApi;
use cordis_rs::Service;

pub struct ContextHistoryPruneService {
    pub api: Box<dyn HistoryPruneApi>,
}

impl Service for ContextHistoryPruneService {
    const NAME: &'static str = "codeagent.context.history-prune";
}
