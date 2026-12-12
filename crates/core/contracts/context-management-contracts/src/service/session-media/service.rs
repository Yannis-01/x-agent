//! session-media 的 Cordis 服务句柄。

use crate::session::session_media::SessionMediaApi;
use cordis_rs::Service;

/// 会话媒体服务槽。
pub struct SessionMediaService {
    /// 业务实现。
    pub api: Box<dyn SessionMediaApi>,
}

impl Service for SessionMediaService {
    const NAME: &'static str = "codeagent.context.session-media";
}
