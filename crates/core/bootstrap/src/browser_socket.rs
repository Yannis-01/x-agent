//! 浏览器 WebSocket 票据协议边界的兼容入口。
//!
//! 票据签发、兑换与连接租约已迁到 `codeagent-plugin-sdk-integration` 的
//! `plugin::browser` 模块；这里只保留宿主中间件与事件流仍在使用的路径常量和类型。

pub(crate) use codeagent_plugin_sdk_integration::plugin::browser::{
    BrowserConnection, PROTOCOL, SOCKET_PATH, TICKET_PATH, BrowserLease, invalid_ticket,
};
