use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::assets::AssetsFromOcMigrateBody;
use core_wire::responses::assets::AssetsFromOcMigrateResponse200;

/// `POST /assets/from-oc/migrate` — Migrate OpenCode assets with user decisions.
pub const ASSETS_FROM_OC_MIGRATE: Contract = Contract {
    id: "assets.from_oc_migrate",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::json::<AssetsFromOcMigrateBody>("AssetMigrateRequest", true),
    responseType: "AssetMigrateResponse",
    method: "POST",
    path: "/assets/from-oc/migrate",
    tags: &["assets"],
    summary: "Migrate OpenCode assets with user decisions",
    description: Some(
        "根据用户决策执行 OpenCode 资产迁移，将 skills/commands/agents/MCP 配置/Extensions/Providers 从 ~/.config/opencode 复制到 ~/.cac 目录",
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
        description: "迁移结果",
        schema: Some(Schema::derived::<AssetsFromOcMigrateResponse200>()),
    },
    capability: Capability {
        resource: "assets",
        action: "from_oc_migrate",
    },
};
