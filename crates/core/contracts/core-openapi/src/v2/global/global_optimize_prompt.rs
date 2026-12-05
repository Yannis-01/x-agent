use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::global::GlobalOptimizePromptBody;
use core_wire::responses::global::GlobalOptimizePromptResponse200;

/// `POST /global/optimize-prompt` — Optimize a user prompt using AI.
pub const GLOBAL_OPTIMIZE_PROMPT: Contract = Contract {
    id: "global.optimizePrompt",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::json::<GlobalOptimizePromptBody>(
        "SessionOptimizePromptRequest",
        true,
    ),
    responseType: "OptimizePromptResponse",
    method: "POST",
    path: "/global/optimize-prompt",
    tags: &["global"],
    summary: "Optimize a user prompt using AI",
    description: Some("Optimizes a user prompt using AI without requiring a session context."),
    auth: Auth {
        kind: "scope",
        scope: Some("sessions:write"),
    },
    paramsSchema: None,
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "Optimization result",
        schema: Some(Schema::derived::<GlobalOptimizePromptResponse200>()),
    },
    capability: Capability {
        resource: "global",
        action: "optimizePrompt",
    },
};
