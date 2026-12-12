use crate::{Auth, Response, Schema, SdkContract};
use core_wire::requests::cron::CronTaskListQuery;
use core_wire::responses::cron::CronTaskListResponse200;

pub const CRON_TASK_LIST: SdkContract = SdkContract::v2("cron.task.list")
    .get("/cron/tasks")
    .public()
    .auth(Auth::scope("cron:read"))
    .query::<CronTaskListQuery>()
    .tags(&["cron"])
    .capability("cron", "list")
    .summary("列出所有定时任务")
    .returns(Response::json_schema(
        200,
        "CronTaskArray",
        "定时任务列表",
        Schema::for_alias::<CronTaskListResponse200, _>(
            core_wire::responses::cron::CronTaskArraySchema,
        ),
    ));
