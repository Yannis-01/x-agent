//! 浏览器认证协议边界的兼容入口。
//!
//! 处理器已迁到 `codeagent-plugin-sdk-integration` 的 `plugin::browser` 模块；这里只保留
//! 宿主访问中间件仍需要的路径常量、签发来源类型与 CSRF 校验。中间件在请求到达插件处理器
//! 之前完成令牌、Origin 与 CSRF 检查，处理器只读取请求扩展里的鉴别结果。

use crate::ServerState;
use axum::http::HeaderMap;

pub(crate) use codeagent_plugin_sdk_integration::plugin::browser::{
    BrowserIssueSource, ISSUE_PATH, REDEEM_PATH, native_required,
};

/// 校验浏览器写请求的 CSRF proof。设备凭据服务缺席时一律拒绝。
pub(crate) fn csrf_matches(state: &ServerState, headers: &HeaderMap) -> bool {
    codeagent_plugin_sdk_integration::plugin::browser::csrf_matches(
        state.devices.as_ref(),
        headers,
    )
}
