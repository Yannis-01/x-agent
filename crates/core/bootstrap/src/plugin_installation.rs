//! bootstrap 内部清单装配使用的插件安装库入口。
//!
//! 安装、撤销与信任根的业务实现由 `extension_management` 提供；这里只保留
//! `plugin_inventory` 使用的兼容入口。

pub(crate) use codeagent_plugin_extension_management::open_local_plugin_store as open_store;
