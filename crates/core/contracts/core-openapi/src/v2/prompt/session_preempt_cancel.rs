use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::prompt::SessionPreemptCancelBody;
use core_wire::requests::prompt::SessionPreemptCancelPath;
use core_wire::requests::prompt::SessionPreemptCancelQuery;
use core_wire::responses::prompt::SessionPreemptCancelResponse200;

pub const SESSION_PREEMPT_CANCEL: SdkContract = SdkContract::v2("session.preempt_cancel")
    .post("/session/{sessionID}/preempt_cancel")
    .public()
    .auth(Auth::scope("prompt:write"))
    .path_params::<SessionPreemptCancelPath>()
    .query::<SessionPreemptCancelQuery>()
    .body(Body::required_json::<SessionPreemptCancelBody>(
        "PreemptCancelRequest",
    ))
    .tags(&["prompt"])
    .client_method("preemptCancel")
    .summary("撤销排队中的插队消息")
    .returns(Response::json::<SessionPreemptCancelResponse200>(
        200,
        "PreemptCancelResponse",
        "逐条撤销结果",
    ));
