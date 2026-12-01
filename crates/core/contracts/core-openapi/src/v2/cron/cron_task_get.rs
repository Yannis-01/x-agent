use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::cron::CronTaskGetPath;
use core_wire::requests::cron::CronTaskGetQuery;
use core_wire::responses::cron::CronTaskGetResponse200;

pub const CRON_TASK_GET: Contract = Contract {
    id: "cron.task.get",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "CronTask",
    method: "GET",
    path: "/cron/tasks/{taskId}",
    tags: &["cron"],
    summary: "查询单个定时任务",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("cron:read"),
    },
    paramsSchema: Some(Schema::of::<CronTaskGetPath>()),
    querySchema: Some(Schema::of::<CronTaskGetQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "定时任务详情（含计算字段 nextFireAt/humanSchedule）",
        schema: Some(Schema::of::<CronTaskGetResponse200>()),
    },
    capability: Capability {
        resource: "cron",
        action: "get",
    },
};
