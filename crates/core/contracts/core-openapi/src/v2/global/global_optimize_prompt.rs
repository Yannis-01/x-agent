use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::global::GlobalOptimizePromptBody;
use core_wire::responses::global::GlobalOptimizePromptResponse200;

/// `POST /global/optimize-prompt` — Optimize a user prompt using AI.
pub const GLOBAL_OPTIMIZE_PROMPT: SdkContract = SdkContract::v2("global.optimizePrompt")
    .post("/global/optimize-prompt")
    .internal()
    .auth(Auth::scope("sessions:write"))
    .body(Body::required_json::<GlobalOptimizePromptBody>(
        "SessionOptimizePromptRequest",
    ))
    .tags(&["global"])
    .summary("Optimize a user prompt using AI")
    .description("Optimizes a user prompt using AI without requiring a session context.")
    .returns(Response::json::<GlobalOptimizePromptResponse200>(
        200,
        "OptimizePromptResponse",
        "Optimization result",
    ));
