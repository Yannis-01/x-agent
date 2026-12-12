use crate::{Auth, Response, Schema, SdkContract};
use core_wire::requests::session::SessionSetActivePath;
use core_wire::requests::session::SessionSetActiveQuery;
use core_wire::responses::session::SessionSetActiveResponse200;

/// `POST /session/{sessionID}/activate` — 设置当前活跃会话（TUI 切换会话时通知 server，仅 TUI 内部使用）。
pub const SESSION_SET_ACTIVE: SdkContract = SdkContract::v2("session.setActive")
    .post("/session/{sessionID}/activate")
    .internal()
    .auth(Auth::scope("sessions:write"))
    .path_params::<SessionSetActivePath>()
    .query::<SessionSetActiveQuery>()
    .tags(&["session"])
    .capability("session", "set_active")
    .summary("设置当前活跃会话（TUI 切换会话时通知 server，仅 TUI 内部使用）")
    .returns(Response::json_schema(
        200,
        "BooleanResponse",
        "设置结果",
        Schema::for_alias::<SessionSetActiveResponse200, _>(
            core_wire::responses::instance::BooleanResponseSchema,
        ),
    ));
