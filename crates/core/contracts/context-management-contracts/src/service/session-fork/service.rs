//! session-fork 的Cordis 服务句柄。

use crate::session::session_fork::SessionForkApi;
use cordis_rs::Service;

pub struct SessionForkService {
    pub api: Box<dyn SessionForkApi>,
}

impl Service for SessionForkService {
    const NAME: &'static str = "codeagent.context.session-fork";
}
