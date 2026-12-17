//! 浏览器认证协议边界的兼容入口。
//!
//! 处理器与签发逻辑位于 `codeagent-plugin-sdk-integration`；这里只保留宿主路由
//! 与访问中间件仍需要的路径常量、签发来源类型和拒绝响应。

pub use codeagent_plugin_sdk_integration::plugin::browser::{
    BrowserIssueSource, ISSUE_PATH, REDEEM_PATH, native_required,
};

#[cfg(test)]
#[path = "../tests/unit/browser.rs"]
mod tests;
