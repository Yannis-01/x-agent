//! context-recap 的Cordis 服务句柄。

use crate::context::context_recap::ContextRecapApi;
use cordis_rs::Service;

pub struct ContextRecapService {
    pub api: Box<dyn ContextRecapApi>,
}

impl Service for ContextRecapService {
    const NAME: &'static str = "codeagent.context.recap";
}
