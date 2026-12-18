//! 询问事件的消息归属：按发起会话定位工具调用所属的助手消息。
//!
//! 查询按发布可见性做一次性查找，不把会话服务声明为依赖：声明后会在它晚发布时
//! 重启本插件，内存里的待审批请求随之丢失。会话服务缺席或会话不可读时保持缺失，
//! 与旧投影闭包的行为一致。

use context_management_contracts::SessionId;
use context_management_contracts::session::service::session::SessionService;
use context_management_contracts::session::{MessageBlock, MessageExt};
use cordis_plugin_sdk::{Context, ServiceVisibility, sdk::PropertyContextExt};

/// 发起指定工具调用的助手消息 ID；会话服务缺席或会话不可读时返回 `None`。
pub(super) fn message_for_tool_call(
    context: &Context,
    session_id: &str,
    call_id: &str,
) -> Option<String> {
    let service = context
        .reflect()
        .get::<SessionService>(ServiceVisibility::Published)
        .ok()?;
    let service = service?;
    let view = service
        .api
        .get_session_messages(&SessionId::from(session_id), None)
        .ok()?;
    view.messages.iter().find_map(|message| {
        message.blocks().iter().find_map(|block| match block {
            MessageBlock::ToolUse { id, .. } if id.as_str() == call_id => {
                Some(message.head().id.0.clone())
            }
            _ => None,
        })
    })
}
