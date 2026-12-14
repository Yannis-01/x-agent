//! context-loopdetect 的 Cordis 服务声明。

use crate::context::context_loopdetect::ContextLoopdetectApi;
use cordis_rs::Service;

pub struct ContextLoopdetectService {
    pub api: Box<dyn ContextLoopdetectApi>,
}

impl Service for ContextLoopdetectService {
    const NAME: &'static str = "codeagent.context.loopdetect";
}
