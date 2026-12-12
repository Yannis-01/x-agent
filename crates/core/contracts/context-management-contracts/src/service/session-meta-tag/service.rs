//! session-meta-tag 的 Cordis 服务声明。

use crate::session::session_meta_tag::SessionMetaTagApi;
use cordis_rs::Service;

pub struct SessionMetaTagService {
    pub api: Box<dyn SessionMetaTagApi>,
}

impl Service for SessionMetaTagService {
    const NAME: &'static str = "codeagent.context.session-meta-tag";
}
