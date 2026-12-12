use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::session::SessionUltraplanBody;
use core_wire::requests::session::SessionUltraplanPath;
use core_wire::requests::session::SessionUltraplanQuery;
use core_wire::responses::session::SessionUltraplanResponse200;

/// `POST /session/{sessionID}/ultraplan` — Run ultraplan for the session.
pub const SESSION_ULTRAPLAN: SdkContract = SdkContract::v2("session.ultraplan")
    .post("/session/{sessionID}/ultraplan")
    .internal()
    .auth(Auth::scope("sessions:write"))
    .path_params::<SessionUltraplanPath>()
    .query::<SessionUltraplanQuery>()
    .body(Body::required_json::<SessionUltraplanBody>(
        "UltraplanRequest",
    ))
    .tags(&["session"])
    .summary("Run ultraplan for the session")
    .description("Triggers an ultraplan planning session. Returns ok/error with optional message.")
    .returns(Response::json::<SessionUltraplanResponse200>(
        200,
        "UltraplanResponse",
        "Ultraplan result",
    ));
