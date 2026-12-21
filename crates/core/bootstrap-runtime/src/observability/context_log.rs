//! Preserve tracing's JSON schema, including nested spans and typed event fields.
use std::fmt;
use tracing::{Event, Subscriber};
use tracing_subscriber::{
    fmt::{
        FmtContext, FormatEvent, format,
        format::{JsonFields, Writer},
    },
    registry::LookupSpan,
};

pub(super) struct ContextJson;

impl<S> FormatEvent<S, JsonFields> for ContextJson
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    fn format_event(
        &self,
        ctx: &FmtContext<'_, S, JsonFields>,
        mut writer: Writer<'_>,
        event: &Event<'_>,
    ) -> fmt::Result {
        let json = format().json();
        if !agent_observation::has_active_context()
            || event.metadata().target() == "agent_observation"
        {
            return json.format_event(ctx, writer, event);
        }
        let mut line = String::new();
        json.format_event(ctx, Writer::new(&mut line), event)?;
        match enriched(&line) {
            Some(record) => writeln!(writer, "{record}"),
            None => writer.write_str(&line),
        }
    }
}

fn enriched(line: &str) -> Option<serde_json::Value> {
    let mut record = serde_json::from_str::<serde_json::Value>(line).ok()?;
    agent_observation::enrich(record.get_mut("fields")?.as_object_mut()?);
    Some(record)
}
