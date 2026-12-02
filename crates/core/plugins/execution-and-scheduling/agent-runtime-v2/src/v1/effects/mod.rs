//! 业务端口的 Cordis 代次适配；具体数据后端由宿主装配。
pub use crate::plugin::v1::effects as plugin;
pub use plugin::*;
mod activity;
pub mod artifact;
pub mod dispatch;
