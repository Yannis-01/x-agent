//! context-dtb 的 Cordis 服务声明。

use cordis_rs::Service;

pub struct ContextDtbService;

impl Service for ContextDtbService {
    const NAME: &'static str = "codeagent.context.dtb";
}
