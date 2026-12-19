//! 插件构造与代次控制；业务服务只发布 SessionStateApi。
use cordis_plugin_sdk::{Context, FiberHandle};
use std::io;

/// 当前工作区唯一的会话队列提供者。
#[derive(Default)]
pub struct SessionStatePlugin;

impl SessionStatePlugin {
    /// 在指定上下文挂载，交由宿主持有代次句柄。
    pub async fn activate(self, context: &Context) -> io::Result<FiberHandle> {
        context.plugin(self, ()).await.map_err(io::Error::other)
    }
}
