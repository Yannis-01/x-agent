use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::cron::CronTaskCreateBody;
use core_wire::requests::cron::CronTaskCreateQuery;
use core_wire::responses::cron::CronTaskCreateResponse200;

pub const CRON_TASK_CREATE: SdkContract = SdkContract::v2("cron.task.create")
    .post("/cron/tasks")
    .public()
    .auth(Auth::scope("cron:write"))
    .query::<CronTaskCreateQuery>()
    .body(Body::required_json::<CronTaskCreateBody>(
        "CronTaskCreateBody",
    ))
    .tags(&["cron"])
    .capability("cron", "create")
    .summary("创建定时任务")
    .returns(Response::json::<CronTaskCreateResponse200>(
        200,
        "CronTask",
        "创建的定时任务（含计算字段 nextFireAt/humanSchedule）",
    ));
