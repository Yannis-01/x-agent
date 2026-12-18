//! `lsp.updated` 的公开事件声明。
//!
//! 注册器形态：登记即声明这个事件发 SSE、实例级发送；路由由信封外层推导，
//! 工作区级信封落一条工作区记录，载荷原样透传。对外的事件名与字段整形在
//! 读侧 `sdk-integration` 的翻译表完成。

use core_runtime_services::public_events::{ErasedMapping, EventDelivery, EventMapping};
use language_service_contracts::LspUpdatedEvent;

/// 声明 `lsp.updated` 走统一信封入口。
pub(super) fn mappings() -> Vec<ErasedMapping> {
    vec![
        EventMapping::<LspUpdatedEvent>::envelope_typed(EventDelivery::Instance).into(),
    ]
}

#[cfg(test)]
#[path = "../../tests/unit/plugin/public_events.rs"]
mod tests;
