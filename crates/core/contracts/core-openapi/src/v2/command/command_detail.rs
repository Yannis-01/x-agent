use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::command::CommandDetailPath;
use core_wire::requests::command::CommandDetailQuery;
use core_wire::responses::command::CommandDetailResponse200;

/// `GET /command/{commandId}/detail` — Get command detail.
pub const COMMAND_DETAIL: Contract = Contract {
    id: "command.detail",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "CommandDetailResponse",
    method: "GET",
    path: "/command/{commandId}/detail",
    tags: &["command"],
    summary: "Get command detail",
    description: Some(
        "只读查询指定命令的详细信息，返回文件路径、描述、版本等元数据。若命令文件不存在，返回 null。",
    ),
    auth: Auth {
        kind: "scope",
        scope: Some("discovery:read"),
    },
    paramsSchema: Some(Schema::derived::<CommandDetailPath>()),
    querySchema: Some(Schema::derived::<CommandDetailQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "命令详情对象，文件不存在时返回 null",
        schema: Some(Schema::for_alias::<CommandDetailResponse200, _>(
            core_wire::responses::command::CommandDetailResponseSchema,
        )),
    },
    capability: Capability {
        resource: "command",
        action: "detail",
    },
};
