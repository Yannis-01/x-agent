use crate::{Auth, Response, SdkContract};
use core_wire::requests::task::TaskGetPath;
use core_wire::responses::task::TaskGetResponse200;

/// `GET /task/{taskId}` — 获取任务详情。
pub const TASK_GET: SdkContract = SdkContract::v2("task.get")
    .get("/task/{taskId}")
    .internal()
    .auth(Auth::scope("tasks:read"))
    .path_params::<TaskGetPath>()
    .tags(&["task"])
    .summary("获取任务详情")
    .returns(Response::json::<TaskGetResponse200>(
        200,
        "TaskResource",
        "任务详情",
    ));
