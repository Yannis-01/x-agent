use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::insights::InsightsGenerateBody;
use core_wire::responses::insights::InsightsGenerateResponse200;

/// `POST /insights/generate` — Generate insights report from session data.
pub const INSIGHTS_GENERATE: SdkContract = SdkContract::v2("insights.generate")
    .post("/insights/generate")
    .internal()
    .auth(Auth::root())
    .body(Body::required_json::<InsightsGenerateBody>("InsightsGenerateRequest"))
    .tags(&["insights"])
    .summary("Generate insights report from session data")
    .description("收集用户会话数据，调用 LLM 进行 facet 提取和叙事性洞察生成，输出 HTML 报告。耗时较长（数分钟）。")
    .returns(Response::json::<InsightsGenerateResponse200>(200, "InsightsGenerateResponse", "Insights report generated successfully"));
