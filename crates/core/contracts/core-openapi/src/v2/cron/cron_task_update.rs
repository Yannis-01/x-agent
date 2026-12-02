use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::cron::CronTaskUpdateBody;
use core_wire::requests::cron::CronTaskUpdatePath;
use core_wire::requests::cron::CronTaskUpdateQuery;
use core_wire::responses::cron::CronTaskUpdateResponse200;

pub const CRON_TASK_UPDATE: Contract = Contract {
    id: "cron.task.update",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::json::<CronTaskUpdateBody>("CronTaskUpdateBody", true),
    responseType: "CronTask",
    method: "PATCH",
    path: "/cron/tasks/{taskId}",
    tags: &["cron"],
    summary: "部分更新定时任务字段",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("cron:write"),
    },
    paramsSchema: Some(Schema::of::<CronTaskUpdatePath>()),
    querySchema: Some(Schema::of::<CronTaskUpdateQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "更新后的定时任务（含新的计算字段）",
        schema: Some(Schema::of::<CronTaskUpdateResponse200>()),
    },
    capability: Capability {
        resource: "cron",
        action: "update",
    },
};
