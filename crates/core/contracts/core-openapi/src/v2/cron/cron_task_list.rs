use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::cron::CronTaskListQuery;
use core_wire::responses::cron::CronTaskListResponse200;

pub const CRON_TASK_LIST: Contract = Contract {
    id: "cron.task.list",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "CronTaskArray",
    method: "GET",
    path: "/cron/tasks",
    tags: &["cron"],
    summary: "列出所有定时任务",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("cron:read"),
    },
    paramsSchema: None,
    querySchema: Some(Schema::of::<CronTaskListQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "定时任务列表",
        schema: Some(Schema::for_alias::<CronTaskListResponse200, _>(
            core_wire::responses::cron::CronTaskArraySchema,
        )),
    },
    capability: Capability {
        resource: "cron",
        action: "list",
    },
};
