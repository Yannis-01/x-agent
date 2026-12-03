//! 扩展上下文插件：把可用的技能与命令目录注入系统提示词。
//!
//! 它只依赖三个契约（提示词服务、技能目录、命令目录），自身不拥有任何
//! 状态。提示词段落每次组装时动态读取目录，因此目录变化无需重新注册。

mod plugin;

pub use plugin::{
    Activation, Entry, ExtensionContextPlugin, Factory, SECTION_NAME, SECTION_PRIORITY, collect,
    render,
};

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
