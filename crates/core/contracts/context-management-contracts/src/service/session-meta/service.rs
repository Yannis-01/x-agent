//! session-meta 的Cordis 服务句柄。

use crate::session::session_meta::{SessionMetaApi, SessionMetaLifecycle};
use cordis_rs::Service;

pub struct SessionMetaService {
    /// 元数据读写与投影重建。
    pub api: Box<dyn SessionMetaApi>,
    /// 会话生命周期门闩：session 在 create/open/close 的同步路径上驱动它。
    pub lifecycle: Box<dyn SessionMetaLifecycle>,
}

impl Service for SessionMetaService {
    const NAME: &'static str = "codeagent.context.session-meta";
}
