//! compact-reactive 的 Cordis 服务声明。

use cordis_rs::Service;

pub struct CompactReactiveService;

impl Service for CompactReactiveService {
    const NAME: &'static str = "codeagent.compact.reactive";
}
