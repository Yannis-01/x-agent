//! SDK 通知协议边界的兼容入口。
//!
//! 正常模式的通知路由与插件由 `codeagent-plugin-sdk-integration` 提供；这里只保留
//! 宿主路由声明需要的路径常量和插件类型。

pub use codeagent_plugin_sdk_integration::notifications::{
    ACKNOWLEDGE_PATH, LIST_PATH, NotificationPlugin,
};
