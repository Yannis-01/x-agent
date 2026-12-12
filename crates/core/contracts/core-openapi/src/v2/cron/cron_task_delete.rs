use crate::{Auth, Response, SdkContract};
use core_wire::requests::cron::CronTaskDeletePath;
use core_wire::requests::cron::CronTaskDeleteQuery;
use core_wire::responses::cron::CronTaskDeleteResponse200;

pub const CRON_TASK_DELETE: SdkContract = SdkContract::v2("cron.task.delete")
    .delete("/cron/tasks/{taskId}")
    .public()
    .auth(Auth::scope("cron:write"))
    .path_params::<CronTaskDeletePath>()
    .query::<CronTaskDeleteQuery>()
    .tags(&["cron"])
    .capability("cron", "delete")
    .summary("删除定时任务（幂等：删除不存在的任务仍返回 deleted=true）")
    .returns(Response::json::<CronTaskDeleteResponse200>(
        200,
        "CronTaskDeleteResult",
        "删除结果",
    ));
