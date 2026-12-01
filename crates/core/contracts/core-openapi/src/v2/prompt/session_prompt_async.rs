use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::prompt::SessionPromptAsyncBody;
use core_wire::requests::prompt::SessionPromptAsyncPath;
use core_wire::requests::prompt::SessionPromptAsyncQuery;
use core_wire::responses::prompt::SessionPromptAsyncResponse202;

pub const SESSION_PROMPT_ASYNC: Contract = Contract {
    id: "session.prompt_async",
    visibility: "public",
    clientMethod: Some("promptAsync"),
    requestType: RequestType::json::<SessionPromptAsyncBody>("PromptAsyncRequest", true),
    responseType: "AcceptedPromptResponse",
    method: "POST",
    path: "/session/{sessionID}/prompt_async",
    tags: &["prompt"],
    summary: "启动 prompt",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("prompt:write"),
    },
    paramsSchema: Some(Schema::of::<SessionPromptAsyncPath>()),
    querySchema: Some(Schema::of::<SessionPromptAsyncQuery>()),
    response: Response {
        kind: "json",
        status: 202,
        description: "已接受的 prompt，返回 promptId 供客户端追踪",
        schema: Some(Schema::of::<SessionPromptAsyncResponse202>()),
    },
    capability: Capability {
        resource: "session",
        action: "prompt_async",
    },
};
