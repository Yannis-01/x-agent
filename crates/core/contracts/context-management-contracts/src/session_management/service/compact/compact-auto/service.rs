//! compact-auto 的 Cordis 服务声明。

use cordis_rs::Service;

pub struct CompactAutoService;

impl Service for CompactAutoService {
    const NAME: &'static str = "codeagent.compact.auto";
}
