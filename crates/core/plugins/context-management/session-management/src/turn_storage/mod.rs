//! 业务端口的 Cordis 代次适配；具体数据后端由宿主装配。
mod persistence;
mod recovery;

pub use crate::plugin::turn_storage as plugin;
pub use persistence::*;
pub use plugin::*;
pub use recovery::*;
