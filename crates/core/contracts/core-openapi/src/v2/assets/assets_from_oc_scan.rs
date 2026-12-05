use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::responses::assets::AssetsFromOcScanResponse200;

/// `POST /assets/from-oc/scan` — Scan OpenCode assets for migration.
pub const ASSETS_FROM_OC_SCAN: Contract = Contract {
    id: "assets.from_oc_scan",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "AssetScanResponse",
    method: "POST",
    path: "/assets/from-oc/scan",
    tags: &["assets"],
    summary: "Scan OpenCode assets for migration",
    description: Some(
        "扫描 ~/.config/opencode 及项目级 .opencode 目录中的可迁移资产，返回待复制项、冲突项、缺失项等扫描结果",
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
        description: "扫描结果",
        schema: Some(Schema::derived::<AssetsFromOcScanResponse200>()),
    },
    capability: Capability {
        resource: "assets",
        action: "from_oc_scan",
    },
};
