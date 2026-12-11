use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::session::SessionCreateQuery;
use core_wire::requests::session::SessionCreateRequest;
use core_wire::responses::session::SessionCreateResponse200;

pub const SESSION_CREATE: SdkContract = SdkContract::v2("session.create")
    .post("/session")
    .public()
    .auth(Auth::scope("sessions:write"))
    .query::<SessionCreateQuery>()
    .body(Body::required_json::<SessionCreateRequest>(
        "SessionCreateRequest",
    ))
    .tags(&["session"])
    .summary("创建会话")
    .returns(Response::json::<SessionCreateResponse200>(
        200,
        "Session",
        "已创建的会话",
    ));
