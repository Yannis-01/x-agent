use crate::{Auth, Response, SdkContract};
use core_wire::requests::cron::CronTaskGetPath;
use core_wire::requests::cron::CronTaskGetQuery;
use core_wire::responses::cron::CronTaskGetResponse200;

pub const CRON_TASK_GET: SdkContract = SdkContract::v2("cron.task.get")
    .get("/cron/tasks/{taskId}")
    .public()
    .auth(Auth::scope("cron:read"))
    .path_params::<CronTaskGetPath>()
    .query::<CronTaskGetQuery>()
    .tags(&["cron"])
    .capability("cron", "get")
    .summary("查询单个定时任务")
    .returns(Response::json::<CronTaskGetResponse200>(
        200,
        "CronTask",
        "定时任务详情（含计算字段 nextFireAt/humanSchedule）",
    ));
