use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::assets::AssetsFromOcMigrateBody;
use core_wire::responses::assets::AssetsFromOcMigrateResponse200;

/// `POST /assets/from-oc/migrate` — Migrate OpenCode assets with user decisions.
pub const ASSETS_FROM_OC_MIGRATE: SdkContract = SdkContract::v2("assets.from_oc_migrate")
    .post("/assets/from-oc/migrate")
    .internal()
    .auth(Auth::root())
    .body(Body::required_json::<AssetsFromOcMigrateBody>("AssetMigrateRequest"))
    .tags(&["assets"])
    .summary("Migrate OpenCode assets with user decisions")
    .description("根据用户决策执行 OpenCode 资产迁移，将 skills/commands/agents/MCP 配置/Extensions/Providers 从 ~/.config/opencode 复制到 ~/.cac 目录")
    .returns(Response::json::<AssetsFromOcMigrateResponse200>(200, "AssetMigrateResponse", "迁移结果"));
