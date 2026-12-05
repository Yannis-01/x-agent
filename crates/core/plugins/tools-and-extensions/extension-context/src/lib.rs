//! 扩展上下文插件：把可用的技能与命令目录作为静态附件注入每次请求。
//!
//! 它只依赖契约（附件服务、斜杠注册表、技能目录、命令目录），自身不拥有
//! 任何状态。附件段每次组装请求时重新求值，因此目录变化无需重新注册。

mod plugin;

pub use plugin::{
    Activation, Entry, ExtensionContextConfig, ExtensionContextPlugin, Factory, MAX_BODY_CHARS,
    MAX_TOTAL_BODY_CHARS, SECTION_NAME, collect, collect_registered, render, render_with_bodies,
};

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
