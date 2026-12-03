//! SDK 事件转换的 Cordis 服务契约，供接收方和发送方插件注入。
use core_contracts::sse_event::ServerEvent;
use core_wire::events::event::Event;
use std::sync::Arc;

pub struct SdkEventConversionService(pub Arc<dyn SdkEventConverter>);
impl cordis_rs::Service for SdkEventConversionService {
    const NAME: &'static str = "sdk.event.conversion";
}

pub trait SdkEventConverter: Send + Sync {
    /// 判断来源是否对应公开 SDK 事件；convert 检查规则和参数。
    fn can_convert(&self, event: &ServerEvent) -> bool;

    /// Ok(None) 表示非公开事件；未登记的公开事件按对应 SDK 契约解码 payload，参数无效时返回 Err。
    fn convert(&self, event: &ServerEvent) -> serde_json::Result<Option<Event>>;
}
