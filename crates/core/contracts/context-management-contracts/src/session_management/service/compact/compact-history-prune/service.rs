//! compact-history-prune 的 Cordis 服务声明。

use cordis_rs::Service;

pub struct CompactHistoryPruneService;

impl Service for CompactHistoryPruneService {
    const NAME: &'static str = "codeagent.compact.history-prune";
}
