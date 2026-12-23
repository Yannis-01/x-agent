use crate::{Auth, Response, Schema, SdkContract};
use core_wire::requests::command::CommandDetailPath;
use core_wire::requests::command::CommandDetailQuery;
use extension_management_contracts::responses::command::{
    CommandDetailResponse, CommandDetailResponseSchema,
};

/// `GET /command/{commandId}/detail` — Get command detail.
pub const COMMAND_DETAIL: SdkContract = SdkContract::v2("command.detail")
    .get("/command/{commandId}/detail")
    .internal()
    .auth(Auth::scope("discovery:read"))
    .path_params::<CommandDetailPath>()
    .query::<CommandDetailQuery>()
    .tags(&["command"])
    .summary("Get command detail")
    .description("只读查询指定命令的详细信息，返回文件路径、描述、版本等元数据，以及命令的标识、名称、所在的级别和正文。若命令文件不存在，返回 null。")
    .returns(Response::json_schema(200, "CommandDetailResponse", "命令详情对象，文件不存在时返回 null", Schema::for_alias::<CommandDetailResponse, _>(
            CommandDetailResponseSchema,
        )));
