//! session-meta-cwd 的Cordis 服务句柄。

use crate::session::session_meta_cwd::SessionMetaCwdApi;
use cordis_rs::Service;

pub struct SessionMetaCwdService {
    pub api: Box<dyn SessionMetaCwdApi>,
}

impl Service for SessionMetaCwdService {
    const NAME: &'static str = "codeagent.context.session-meta-cwd";
}
