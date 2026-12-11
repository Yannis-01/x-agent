use crate::{Auth, Response, SdkContract};
use core_wire::events::global::GlobalEventEvent200TextEventStream;
use core_wire::requests::event::GlobalEventQuery;

pub const GLOBAL_EVENT: SdkContract = SdkContract::v1("global.event")
    .get("/global/event")
    .public()
    .auth(Auth::scope("events:global:read"))
    .query::<GlobalEventQuery>()
    .tags(&["global"])
    .summary("Stream global events")
    .description("Named global SSE events in a fixed {directory,payload} envelope; requires launcher authority. The Server output adapter uses the business event name, without SSE id or checkpoint frames. Process events appear only in the unfiltered global view. An optional cursor selects the journal read position without changing this output format; Last-Event-ID takes precedence.")
    .returns(Response::sse::<GlobalEventEvent200TextEventStream>(200, "GlobalEvent", "Global event stream adapter"));
