use crate::{Auth, Response, Schema, SdkContract};
use core_wire::requests::task::TaskListQuery;
use core_wire::responses::task::TaskListResponse200;

/// `GET /task` — 列出运行时任务。
pub const TASK_LIST: SdkContract = SdkContract::v2("task.list")
    .get("/task")
    .internal()
    .auth(Auth::scope("tasks:read"))
    .query::<TaskListQuery>()
    .tags(&["task"])
    .summary("列出运行时任务")
    .returns(Response::json_schema(
        200,
        "TaskResourceArray",
        "运行时任务列表",
        Schema::for_alias::<TaskListResponse200, _>(
            core_wire::responses::task::TaskResourceArraySchema,
        ),
    ));
