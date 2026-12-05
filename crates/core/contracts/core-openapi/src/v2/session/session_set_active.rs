use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::session::SessionSetActivePath;
use core_wire::requests::session::SessionSetActiveQuery;
use core_wire::responses::session::SessionSetActiveResponse200;

/// `POST /session/{sessionID}/activate` — 设置当前活跃会话（TUI 切换会话时通知 server，仅 TUI 内部使用）。
pub const SESSION_SET_ACTIVE: Contract = Contract {
    id: "session.setActive",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "BooleanResponse",
    method: "POST",
    path: "/session/{sessionID}/activate",
    tags: &["session"],
    summary: "设置当前活跃会话（TUI 切换会话时通知 server，仅 TUI 内部使用）",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("sessions:write"),
    },
    paramsSchema: Some(Schema::derived::<SessionSetActivePath>()),
    querySchema: Some(Schema::derived::<SessionSetActiveQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "设置结果",
        schema: Some(Schema::for_alias::<SessionSetActiveResponse200, _>(
            core_wire::responses::instance::BooleanResponseSchema,
        )),
    },
    capability: Capability {
        resource: "session",
        action: "set_active",
    },
};
