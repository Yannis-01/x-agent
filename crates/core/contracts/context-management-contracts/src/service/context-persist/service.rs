//! context-persist 的 Cordis 服务声明。

use cordis_rs::Service;

pub struct ContextPersistService;

impl Service for ContextPersistService {
    const NAME: &'static str = "codeagent.context.persist";
}
