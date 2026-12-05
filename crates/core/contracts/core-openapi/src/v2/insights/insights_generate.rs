use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::insights::InsightsGenerateBody;
use core_wire::responses::insights::InsightsGenerateResponse200;

/// `POST /insights/generate` — Generate insights report from session data.
pub const INSIGHTS_GENERATE: Contract = Contract {
    id: "insights.generate",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::json::<InsightsGenerateBody>("InsightsGenerateRequest", true),
    responseType: "InsightsGenerateResponse",
    method: "POST",
    path: "/insights/generate",
    tags: &["insights"],
    summary: "Generate insights report from session data",
    description: Some(
        "收集用户会话数据，调用 LLM 进行 facet 提取和叙事性洞察生成，输出 HTML 报告。耗时较长（数分钟）。",
    ),
    auth: Auth {
        kind: "root",
        scope: None,
    },
    paramsSchema: None,
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "Insights report generated successfully",
        schema: Some(Schema::derived::<InsightsGenerateResponse200>()),
    },
    capability: Capability {
        resource: "insights",
        action: "generate",
    },
};
