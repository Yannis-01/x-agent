use crate::{Auth, Response, Schema, SdkContract};
use core_wire::requests::session::SessionDeletePath;
use core_wire::requests::session::SessionDeleteQuery;
use core_wire::responses::session::SessionDeleteResponse200;

pub const SESSION_DELETE: SdkContract = SdkContract::v1("session.delete")
    .delete("/session/{sessionID}")
    .public()
    .auth(Auth::scope("sessions:write"))
    .path_params::<SessionDeletePath>()
    .query::<SessionDeleteQuery>()
    .tags(&["session"])
    .summary("删除会话")
    .returns(Response::json_schema(
        200,
        "BooleanResponse",
        "Deleted session",
        Schema::for_alias::<SessionDeleteResponse200, _>(
            core_wire::responses::instance::BooleanResponseSchema,
        ),
    ));
