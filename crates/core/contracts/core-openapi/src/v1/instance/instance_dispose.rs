use crate::{Auth, Response, Schema, SdkContract};
use core_wire::requests::instance::InstanceDisposeQuery;
use core_wire::responses::instance::InstanceDisposeResponse200;

pub const INSTANCE_DISPOSE: SdkContract = SdkContract::v1("instance.dispose")
    .post("/instance/dispose")
    .public()
    .auth(Auth::scope("instances:write"))
    .query::<InstanceDisposeQuery>()
    .tags(&["instance"])
    .summary("Dispose current instance")
    .returns(Response::json_schema(
        200,
        "BooleanResponse",
        "Instance disposed",
        Schema::for_alias::<InstanceDisposeResponse200, _>(
            core_wire::responses::instance::BooleanResponseSchema,
        ),
    ));
