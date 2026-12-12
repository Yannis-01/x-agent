//! session-revert 的 Cordis 服务声明。

use crate::session::session_revert::SessionRevertApi;
use cordis_rs::Service;

/// session-revert 的 Cordis 服务句柄。
pub struct SessionRevertService {
    /// 回退业务接口。
    pub api: Box<dyn SessionRevertApi>,
}

impl Service for SessionRevertService {
    const NAME: &'static str = "codeagent.context.session-revert";
}
