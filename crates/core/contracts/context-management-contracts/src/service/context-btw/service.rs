//! context-btw 的Cordis 服务句柄。

use crate::context::context_btw::ContextBtwApi;
use cordis_rs::Service;

pub struct ContextBtwService {
    pub api: Box<dyn ContextBtwApi>,
}

impl Service for ContextBtwService {
    const NAME: &'static str = "codeagent.context.btw";
}
