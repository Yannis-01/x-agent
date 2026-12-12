use crate::{Auth, Response, SdkContract};
use core_wire::requests::task::TaskCancelPath;
use core_wire::responses::task::TaskCancelResponse200;

/// `POST /task/{taskId}/cancel` — 取消任务。
pub const TASK_CANCEL: SdkContract = SdkContract::v2("task.cancel")
    .post("/task/{taskId}/cancel")
    .internal()
    .auth(Auth::scope("tasks:write"))
    .path_params::<TaskCancelPath>()
    .tags(&["task"])
    .summary("取消任务")
    .returns(Response::json::<TaskCancelResponse200>(
        200,
        "TaskResource",
        "取消后的任务状态",
    ));
