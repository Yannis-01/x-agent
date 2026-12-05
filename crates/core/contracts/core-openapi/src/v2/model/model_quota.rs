use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::model::ModelQuotaPath;
use core_wire::responses::model::ModelQuotaResponse200;

/// `GET /model/{modelId}/quota` — 获取模型 token 额度信息。
pub const MODEL_QUOTA: Contract = Contract {
    id: "model.quota",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "ModelQuotaResponse",
    method: "GET",
    path: "/model/{modelId}/quota",
    tags: &["model"],
    summary: "获取模型 token 额度信息",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("providers:read"),
    },
    paramsSchema: Some(Schema::derived::<ModelQuotaPath>()),
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "模型配额信息",
        schema: Some(Schema::derived::<ModelQuotaResponse200>()),
    },
    capability: Capability {
        resource: "model",
        action: "quota",
    },
};
