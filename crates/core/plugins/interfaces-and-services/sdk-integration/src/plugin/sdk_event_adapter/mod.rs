//! SDK 类型转换与公开事件适配入口；SSE 兼容发送头独立消费规范事件外层。
mod conversions;
pub(super) mod output;

use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, ResourceError, Service};
use core_contracts::sse_event::ServerEvent;
use core_wire::events::event::Event;
use sdk_integration_contracts::services::sdk_event_conversion::{
    SdkEventConversionService, SdkEventConverter,
};
use serde_json::json;
use std::{collections::HashSet, io, sync::Arc};

pub struct SdkEventAdapterPlugin;

pub use super::public_events::PublicEventAdaptersPlugin as PublicEventAdapterPlugin;

pub struct Converter {
    public_types: HashSet<String>,
}

impl Converter {
    fn from_contract() -> io::Result<Self> {
        // 与 OpenAPI /event 使用同一个联合类型。只取联合成员的判别值，
        // 避免把同一文档里被引用的内部类型误认为可公开的事件。
        let schema = schemars::schema_for!(Event).to_value();
        let invalid = || io::Error::other("invalid SDK event union schema");
        let branches = schema["oneOf"].as_array().ok_or_else(invalid)?;
        let mut public_types = HashSet::new();
        for branch in branches {
            let pointer = branch["$ref"]
                .as_str()
                .and_then(|s| s.strip_prefix('#'))
                .ok_or_else(invalid)?;
            let definition = schema.pointer(pointer).ok_or_else(invalid)?;
            let name = definition["properties"]["type"]["const"]
                .as_str()
                .ok_or_else(invalid)?;
            public_types.insert(name.to_owned());
        }
        if public_types.is_empty() {
            return Err(invalid());
        }
        Ok(Self { public_types })
    }
}

impl SdkEventConverter<Event> for Converter {
    fn can_convert(&self, event: &ServerEvent) -> bool {
        let source_type = event.event_type.as_str();
        conversions::rule(source_type).is_some() || self.public_types.contains(source_type)
    }

    fn convert(&self, event: &ServerEvent) -> serde_json::Result<Option<Event>> {
        let source_type = event.event_type.as_str();
        if let Some(convert) = conversions::rule(source_type) {
            return convert(event).map(Some);
        }
        if !self.public_types.contains(source_type) {
            return Ok(None);
        }
        serde_json::from_value::<Event>(json!({
            "id": event.id, "type": source_type, "properties": event.payload
        }))
        .map(Some)
    }
}

impl Plugin for SdkEventAdapterPlugin {
    type Config = ();
    type Input = Arc<Converter>;
    type PrepareError = io::Error;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        SdkEventConversionService::<Event>::NAME
    }
    fn prepare(&self, _: ()) -> io::Result<Arc<Converter>> {
        Converter::from_contract().map(Arc::new)
    }
    fn inject(&self, _: &Arc<Converter>) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        input: &Arc<Converter>,
    ) -> Result<(), ResourceError> {
        ctx.provide(Arc::new(SdkEventConversionService(input.clone())))?;
        Ok(())
    }
}
