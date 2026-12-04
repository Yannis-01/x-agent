//! session-meta-title 的 Cordis 服务声明。

use crate::session::session_meta_title::SessionMetaTitleApi;
use cordis_rs::Service;

pub struct SessionMetaTitleService {
    pub api: Box<dyn SessionMetaTitleApi>,
}

impl Service for SessionMetaTitleService {
    const NAME: &'static str = "codeagent.context.session-meta-title";
}
