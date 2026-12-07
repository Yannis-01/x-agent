//! 扩展上下文插件：把模型可以调用的技能与命令作为静态附件注入每次请求。
//!
//! 它只依赖契约（附件服务、斜杠注册表、技能目录、命令目录），自身不拥有
//! 任何状态。附件段每次组装请求时重新求值，因此目录变化无需重新注册。
//! 技能搜索开启时只注入常驻的扩展，见 `plugin` 模块的说明。

mod plugin;

pub use plugin::{
    Activation, Entry, ExtensionContextPlugin, Factory, MAX_LISTING_CHARS, MAX_LISTING_DESC_CHARS,
    SECTION_NAME, apply_budget, collect, describe, listing_budget, render,
};

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
