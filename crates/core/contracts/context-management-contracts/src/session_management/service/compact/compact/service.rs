//! compact 的Cordis 服务句柄。

use crate::session_management::compact::CompactApi;
use cordis_rs::Service;

pub struct CompactService {
    pub api: Box<dyn CompactApi>,
}

impl Service for CompactService {
    const NAME: &'static str = "codeagent.compact";
}
