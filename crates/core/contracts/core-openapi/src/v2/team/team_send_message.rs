use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::team::TeamSendMessageBody;
use core_wire::requests::team::TeamSendMessagePath;
use core_wire::responses::team::TeamSendMessageResponse200;

/// `POST /team/{teamName}/messages` — 向 teammate 发送文本消息。
pub const TEAM_SEND_MESSAGE: Contract = Contract {
    id: "team.sendMessage",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::json::<TeamSendMessageBody>("TeamMessageRequest", true),
    responseType: "TeamMessageResponse",
    method: "POST",
    path: "/team/{teamName}/messages",
    tags: &["team"],
    summary: "向 teammate 发送文本消息",
    description: None,
    auth: Auth {
        kind: "internal",
        scope: None,
    },
    paramsSchema: Some(Schema::derived::<TeamSendMessagePath>()),
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "发送结果",
        schema: Some(Schema::derived::<TeamSendMessageResponse200>()),
    },
    capability: Capability {
        resource: "team",
        action: "sendMessage",
    },
};
