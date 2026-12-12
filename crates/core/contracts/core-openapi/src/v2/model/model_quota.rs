use crate::{Auth, Response, SdkContract};
use core_wire::requests::model::ModelQuotaPath;
use core_wire::responses::model::ModelQuotaResponse200;

/// `GET /model/{modelId}/quota` — 获取模型 token 额度信息。
pub const MODEL_QUOTA: SdkContract = SdkContract::v2("model.quota")
    .get("/model/{modelId}/quota")
    .internal()
    .auth(Auth::scope("providers:read"))
    .path_params::<ModelQuotaPath>()
    .tags(&["model"])
    .summary("获取模型 token 额度信息")
    .returns(Response::json::<ModelQuotaResponse200>(
        200,
        "ModelQuotaResponse",
        "模型配额信息",
    ));
