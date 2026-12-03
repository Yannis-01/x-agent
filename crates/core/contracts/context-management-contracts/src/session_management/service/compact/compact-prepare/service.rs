//! compact-prepare 的 Cordis 服务声明。

use cordis_rs::Service;

pub struct CompactPrepareService;

impl Service for CompactPrepareService {
    const NAME: &'static str = "codeagent.compact.prepare";
}
