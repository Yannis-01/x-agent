//! 浏览器 WebSocket 票据协议边界的兼容入口。
//!
//! 票据签发、兑换与连接租约位于 `codeagent-plugin-sdk-integration`；这里只保留
//! 宿主中间件与事件流仍需要的路径常量和类型。

pub use codeagent_plugin_sdk_integration::plugin::browser::{
    BrowserConnection, BrowserLease, PROTOCOL, SOCKET_PATH, TICKET_PATH, invalid_ticket,
};
