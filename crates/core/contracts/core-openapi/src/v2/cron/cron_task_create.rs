use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::cron::CronTaskCreateBody;
use core_wire::requests::cron::CronTaskCreateQuery;
use core_wire::responses::cron::CronTaskCreateResponse200;

pub const CRON_TASK_CREATE: Contract = Contract {
    id: "cron.task.create",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::json::<CronTaskCreateBody>("CronTaskCreateBody", true),
    responseType: "CronTask",
    method: "POST",
    path: "/cron/tasks",
    tags: &["cron"],
    summary: "创建定时任务",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("cron:write"),
    },
    paramsSchema: None,
    querySchema: Some(Schema::of::<CronTaskCreateQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "创建的定时任务（含计算字段 nextFireAt/humanSchedule）",
        schema: Some(Schema::of::<CronTaskCreateResponse200>()),
    },
    capability: Capability {
        resource: "cron",
        action: "create",
    },
};
