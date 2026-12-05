use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::model::ModelsWorkspaceQuery;
use core_wire::responses::model::ModelsWorkspaceResponse200;

/// `GET /model/workspace` — 获取工作空间模型拦截状态。
pub const MODELS_WORKSPACE: Contract = Contract {
    id: "models.workspace",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "ModelsWorkspaceResponse",
    method: "GET",
    path: "/model/workspace",
    tags: &["model"],
    summary: "获取工作空间模型拦截状态",
    description: Some(
        "返回当前工作空间的 KIA 仓库状态和外部 AI 工具禁用状态，供 SDK/外部客户端判断。",
    ),
    auth: Auth {
        kind: "public",
        scope: None,
    },
    paramsSchema: None,
    querySchema: Some(Schema::derived::<ModelsWorkspaceQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "工作空间模型拦截状态",
        schema: Some(Schema::derived::<ModelsWorkspaceResponse200>()),
    },
    capability: Capability {
        resource: "models",
        action: "workspace",
    },
};
