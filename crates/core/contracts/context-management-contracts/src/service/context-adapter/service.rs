//! context-adapter 的Cordis 服务句柄。

use crate::context::context_adapter::ContextAdapterApi;
use cordis_rs::Service;

pub struct ContextAdapterService {
    pub api: Box<dyn ContextAdapterApi>,
}

impl Service for ContextAdapterService {
    const NAME: &'static str = "codeagent.context.adapter";
}
