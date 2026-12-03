//! session-revert 的 Cordis 服务声明。

use cordis_rs::Service;

pub struct SessionRevertService;

impl Service for SessionRevertService {
    const NAME: &'static str = "codeagent.context.session-revert";
}
