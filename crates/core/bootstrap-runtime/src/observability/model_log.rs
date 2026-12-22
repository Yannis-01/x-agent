//! 将模型事件的数值字段写成日志约定中的 tokens JSON 对象。

use serde_json::{Map, Value, json};
use std::fmt;
use tracing::{
    Event, Subscriber,
    field::{Field, Visit},
};
use tracing_subscriber::{
    fmt::{
        FmtContext, FormatEvent, FormatFields,
        format::Writer,
        time::{FormatTime, SystemTime},
    },
    registry::LookupSpan,
};

pub(super) struct ModelLogFormat;

impl<S, N> FormatEvent<S, N> for ModelLogFormat
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    N: for<'a> FormatFields<'a> + 'static,
{
    fn format_event(
        &self,
        _: &FmtContext<'_, S, N>,
        mut writer: Writer<'_>,
        event: &Event<'_>,
    ) -> fmt::Result {
        let mut timestamp = String::new();
        SystemTime.format_time(&mut Writer::new(&mut timestamp))?;
        let mut fields = ModelFields::default();
        event.record(&mut fields);
        let mut fields = fields.0;
        agent_observation::enrich(&mut fields);
        for key in ["ttft", "stopReason", "enable_thinking"] {
            fields.entry(key).or_insert(Value::Null);
        }
        let tokens: Map<String, Value> = ["in", "out", "cache_read", "cache_create"]
            .into_iter()
            .map(|key| {
                (
                    key.to_owned(),
                    fields
                        .remove(&format!("token_{key}"))
                        .unwrap_or(Value::Null),
                )
            })
            .collect();
        fields.insert("tokens".into(), Value::Object(tokens));
        let line = json!({
            "timestamp": timestamp,
            "level": event.metadata().level().as_str(),
            "pid": std::process::id(),
            "target": "agent",
            "fields": fields,
        });
        writeln!(writer, "{line}")
    }
}

#[derive(Default)]
struct ModelFields(Map<String, Value>);

impl Visit for ModelFields {
    fn record_u64(&mut self, field: &Field, value: u64) {
        self.0.insert(field.name().into(), value.into());
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.0.insert(field.name().into(), value.into());
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.insert(field.name().into(), value.into());
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        // Tracing 的固定正文以 fmt::Arguments 交付。
        if field.name() == "message" {
            self.0.insert("message".into(), format!("{value:?}").into());
        }
    }
}
