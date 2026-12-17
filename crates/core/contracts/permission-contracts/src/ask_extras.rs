//! 询问用户之前的扩展挂点：其他插件在审批请求创建之前，向即将随通知事件发出的扩展数据
//! 里补充信息。
//!
//! 事件是 waterfall：审批插件发起，每个监听器拿到上游当前的 [`PermissionAskExtrasArgs`]，
//! 返回补充或修改后的参数交给下游。没有监听器或监听器原样返回时，扩展数据保持为空。
//! 扩展数据里的键和值由放入它的插件自己约定，审批插件不解释、不修改，只原样带进
//! `permission-approval/request.asked` 等通知事件。

use crate::events::EventExtras;
use cordis_plugin_sdk::Event;

/// `permission-approval/request.will_ask` 的参数：即将创建的审批请求的定位信息和当前扩展数据。
#[derive(Clone, Debug, PartialEq)]
pub struct PermissionAskExtrasArgs {
    /// 发起询问的主体。
    pub subject: String,
    /// 询问所属的工作区。
    pub workspace: Option<String>,
    /// 询问所属的会话。
    pub session: Option<String>,
    /// 发起询问的工具调用 ID；非工具来源的询问为空。
    pub call_id: Option<String>,
    /// 发起询问的工具名；非工具来源的询问为空。
    pub tool_name: Option<String>,
    /// 其他插件补充的扩展数据。监听器修改它之后把整个参数交给下游。
    pub extras: EventExtras,
}

/// `permission-approval/request.will_ask`：审批请求创建之前补充扩展数据的 waterfall 事件。
///
/// 审批插件在创建请求之前派发，用最终返回的 `extras` 组装请求。监听器应当只修改
/// [`PermissionAskExtrasArgs::extras`]，定位信息是只读的路由事实。
pub struct PermissionRequestWillAsk;

impl Event for PermissionRequestWillAsk {
    const NAME: &'static str = "permission-approval/request.will_ask";
    type Args = PermissionAskExtrasArgs;
    type Output = PermissionAskExtrasArgs;
}
