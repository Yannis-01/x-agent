use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::task::TaskGetPath;
use core_wire::responses::task::TaskGetResponse200;

/// `GET /task/{taskId}` — 获取任务详情。
pub const TASK_GET: Contract = Contract {
    id: "task.get",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "TaskResource",
    method: "GET",
    path: "/task/{taskId}",
    tags: &["task"],
    summary: "获取任务详情",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("tasks:read"),
    },
    paramsSchema: Some(Schema::derived::<TaskGetPath>()),
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "任务详情",
        schema: Some(Schema::derived::<TaskGetResponse200>()),
    },
    capability: Capability {
        resource: "task",
        action: "get",
    },
};
