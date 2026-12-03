//! session-history 的Cordis 服务句柄。

use crate::session::session_history::SessionHistoryApi;
use cordis_rs::Service;

pub struct SessionHistoryService {
    pub api: Box<dyn SessionHistoryApi>,
}

impl Service for SessionHistoryService {
    const NAME: &'static str = "codeagent.context.session-history";
}
