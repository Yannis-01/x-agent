use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::cron::CronTaskDeletePath;
use core_wire::requests::cron::CronTaskDeleteQuery;
use core_wire::responses::cron::CronTaskDeleteResponse200;

pub const CRON_TASK_DELETE: Contract = Contract {
    id: "cron.task.delete",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "CronTaskDeleteResult",
    method: "DELETE",
    path: "/cron/tasks/{taskId}",
    tags: &["cron"],
    summary: "删除定时任务（幂等：删除不存在的任务仍返回 deleted=true）",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("cron:write"),
    },
    paramsSchema: Some(Schema::of::<CronTaskDeletePath>()),
    querySchema: Some(Schema::of::<CronTaskDeleteQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "删除结果",
        schema: Some(Schema::of::<CronTaskDeleteResponse200>()),
    },
    capability: Capability {
        resource: "cron",
        action: "delete",
    },
};
