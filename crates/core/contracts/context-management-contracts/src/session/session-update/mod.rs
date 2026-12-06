//! `session.update` 的扩展点：会话模块不拥有的更新字段交给订阅方处理。

mod events;

pub use events::*;