use crate::{Auth, Response, Schema, SdkContract};
use core_wire::requests::command::CommandListQuery;
use core_wire::responses::command::CommandListResponse200;

pub const COMMAND_LIST: SdkContract = SdkContract::v2("command.list")
    .get("/command")
    .public()
    .auth(Auth::scope("discovery:read"))
    .query::<CommandListQuery>()
    .tags(&["command"])
    .summary("List commands")
    .returns(Response::json_schema(
        200,
        "CommandInfoArray",
        "Commands",
        Schema::for_alias::<CommandListResponse200, _>(
            core_wire::responses::command::CommandInfoArraySchema,
        ),
    ));
