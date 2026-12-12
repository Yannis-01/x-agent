use crate::{Auth, Response, SdkContract};
use core_wire::events::event::EventSubscribeEvent200TextEventStream;
use core_wire::requests::event::EventSubscribeQuery;

pub const EVENT_SUBSCRIBE: SdkContract = SdkContract::v2("event.subscribe")
    .get("/event")
    .public()
    .auth(Auth::scope("sessions:read"))
    .query::<EventSubscribeQuery>()
    .tags(&["event"])
    .summary("Stream instance events")
    .description("Named SSE events for exactly one of workspace or its directory alias. The Server output adapter emits {id,type,properties} with the business event name, without SSE id or checkpoint frames. An optional cursor selects the journal read position without changing this output format; Last-Event-ID takes precedence.")
    .returns(Response::sse::<EventSubscribeEvent200TextEventStream>(200, "Event", "Server-sent event stream for the instance"));
