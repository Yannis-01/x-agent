//! context-loopdetect 的 Cordis 服务声明。

use cordis_rs::Service;

pub struct ContextLoopdetectService;

impl Service for ContextLoopdetectService {
    const NAME: &'static str = "codeagent.context.loopdetect";
}
