use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::cron::CronTaskUpdateBody;
use core_wire::requests::cron::CronTaskUpdatePath;
use core_wire::requests::cron::CronTaskUpdateQuery;
use core_wire::responses::cron::CronTaskUpdateResponse200;

pub const CRON_TASK_UPDATE: SdkContract = SdkContract::v2("cron.task.update")
    .patch("/cron/tasks/{taskId}")
    .public()
    .auth(Auth::scope("cron:write"))
    .path_params::<CronTaskUpdatePath>()
    .query::<CronTaskUpdateQuery>()
    .body(Body::required_json::<CronTaskUpdateBody>(
        "CronTaskUpdateBody",
    ))
    .tags(&["cron"])
    .capability("cron", "update")
    .summary("部分更新定时任务字段")
    .returns(Response::json::<CronTaskUpdateResponse200>(
        200,
        "CronTask",
        "更新后的定时任务（含新的计算字段）",
    ));
