//! `workspace_management` 的 Cordis 适配入口：解析依赖、发布服务、注册事件监听与 HTTP 路由，
//! 并在后台完成启动对账。

mod factory;
mod listeners;
mod reconcile;
mod workspace;

pub use factory::{Activation, Factory};
pub use workspace::{WorkspaceConfig, WorkspacePlugin};
