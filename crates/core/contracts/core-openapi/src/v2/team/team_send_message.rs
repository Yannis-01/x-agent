use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::team::TeamSendMessageBody;
use core_wire::requests::team::TeamSendMessagePath;
use core_wire::responses::team::TeamSendMessageResponse200;

/// `POST /team/{teamName}/messages` — 向 teammate 发送文本消息。
pub const TEAM_SEND_MESSAGE: SdkContract = SdkContract::v2("team.sendMessage")
    .post("/team/{teamName}/messages")
    .internal()
    .auth(Auth::internal())
    .path_params::<TeamSendMessagePath>()
    .body(Body::required_json::<TeamSendMessageBody>(
        "TeamMessageRequest",
    ))
    .tags(&["team"])
    .summary("向 teammate 发送文本消息")
    .returns(Response::json::<TeamSendMessageResponse200>(
        200,
        "TeamMessageResponse",
        "发送结果",
    ));
