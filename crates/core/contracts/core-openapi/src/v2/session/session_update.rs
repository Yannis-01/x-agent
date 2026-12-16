use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::session::SessionUpdatePath;
use core_wire::requests::session::SessionUpdateQuery;
use core_wire::responses::session::SessionUpdateResponse200;
use model_selection_contracts::SessionUpdateV2;

pub const SESSION_UPDATE: SdkContract = SdkContract::v2("session.update")
    .patch("/session/{sessionID}")
    .public()
    .auth(Auth::scope("sessions:write"))
    .path_params::<SessionUpdatePath>()
    .query::<SessionUpdateQuery>()
    .body(Body::required_json::<SessionUpdateV2>(
        "SessionUpdateRequestV2",
    ))
    .tags(&["session"])
    .description(
        "单独提交 model 对象切换会话模型。对有权保存偏好的持久会话，同时同步个人偏好、用户配置和项目本地配置。响应 metadata.model_sync 的 preference、user、project 分别标记同步结果。传 null 只将该会话恢复到当前默认模型，省略 model 保留原选择。",
    )
    .summary("更新会话")
    .returns(Response::json::<SessionUpdateResponse200>(
        200,
        "Session",
        "已更新的会话",
    ));
