//! session-worktree 的Cordis 服务句柄。

use crate::session::session_worktree::SessionWorktreeApi;
use cordis_rs::Service;

pub struct SessionWorktreeService {
    pub api: Box<dyn SessionWorktreeApi>,
}

impl Service for SessionWorktreeService {
    const NAME: &'static str = "codeagent.context.session-worktree";
}
