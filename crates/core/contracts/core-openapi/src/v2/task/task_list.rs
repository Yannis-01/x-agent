use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::task::TaskListQuery;
use core_wire::responses::task::TaskListResponse200;

/// `GET /task` — 列出运行时任务。
pub const TASK_LIST: Contract = Contract {
    id: "task.list",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "TaskResourceArray",
    method: "GET",
    path: "/task",
    tags: &["task"],
    summary: "列出运行时任务",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("tasks:read"),
    },
    paramsSchema: None,
    querySchema: Some(Schema::derived::<TaskListQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "运行时任务列表",
        schema: Some(Schema::for_alias::<TaskListResponse200, _>(
            core_wire::responses::task::TaskResourceArraySchema,
        )),
    },
    capability: Capability {
        resource: "task",
        action: "list",
    },
};
