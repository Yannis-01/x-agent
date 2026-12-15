use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::session::SessionUpdatePath;
use core_wire::requests::session::SessionUpdateQuery;
use core_wire::responses::session::SessionUpdateResponse200;
use model_selection_contracts::SessionUpdateV2;

pub const SESSION_UPDATE: SdkContract = SdkContract::v2("session.update")
    .patch("/session/{sessionID}")
    .public()
    .auth(Auth::scope("sessions:write"))
    .path_params::<SessionUpdatePath>()
    .query::<SessionUpdateQuery>()
    .body(Body::required_json::<SessionUpdateV2>(
        "SessionUpdateRequestV2",
    ))
    .tags(&["session"])
    .summary("更新会话")
    .returns(Response::json::<SessionUpdateResponse200>(
        200,
        "Session",
        "已更新的会话",
    ));
