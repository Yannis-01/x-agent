use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::find::FindFilesQuery;
use core_wire::responses::find::FindFilesResponse200;

pub const FIND_FILES: Contract = Contract {
    id: "find.files",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "SearchFilePathArray",
    method: "GET",
    path: "/find/file",
    tags: &["find"],
    summary: "Find files",
    description: Some("在指定工作目录下按文件名模糊匹配查找文件，返回匹配到的文件路径字符串数组。"),
    auth: Auth {
        kind: "scope",
        scope: Some("search:read"),
    },
    paramsSchema: None,
    querySchema: Some(Schema::of::<FindFilesQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "File search matches",
        schema: Some(Schema::for_alias::<FindFilesResponse200, _>(
            core_wire::responses::find::SearchFilePathArraySchema,
        )),
    },
    capability: Capability {
        resource: "find",
        action: "files",
    },
};
