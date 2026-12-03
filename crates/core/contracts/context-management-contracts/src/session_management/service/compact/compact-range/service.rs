//! compact-range 的 Cordis 服务声明。

use cordis_rs::Service;

pub struct CompactRangeService;

impl Service for CompactRangeService {
    const NAME: &'static str = "codeagent.compact.range";
}
