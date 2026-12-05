use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::task::TaskCancelPath;
use core_wire::responses::task::TaskCancelResponse200;

/// `POST /task/{taskId}/cancel` — 取消任务。
pub const TASK_CANCEL: Contract = Contract {
    id: "task.cancel",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "TaskResource",
    method: "POST",
    path: "/task/{taskId}/cancel",
    tags: &["task"],
    summary: "取消任务",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("tasks:write"),
    },
    paramsSchema: Some(Schema::derived::<TaskCancelPath>()),
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "取消后的任务状态",
        schema: Some(Schema::derived::<TaskCancelResponse200>()),
    },
    capability: Capability {
        resource: "task",
        action: "cancel",
    },
};
