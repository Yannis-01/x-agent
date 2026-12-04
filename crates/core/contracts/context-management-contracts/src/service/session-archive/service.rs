//! session-archive 的Cordis 服务句柄。

use crate::session::session_archive::SessionArchiveApi;
use cordis_rs::Service;

pub struct SessionArchiveService {
    pub api: Box<dyn SessionArchiveApi>,
}

impl Service for SessionArchiveService {
    const NAME: &'static str = "codeagent.context.session-archive";
}
