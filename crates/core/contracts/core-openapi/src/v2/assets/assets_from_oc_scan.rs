use crate::{Auth, Response, SdkContract};
use core_wire::responses::assets::AssetsFromOcScanResponse200;

/// `POST /assets/from-oc/scan` — Scan OpenCode assets for migration.
pub const ASSETS_FROM_OC_SCAN: SdkContract = SdkContract::v2("assets.from_oc_scan")
    .post("/assets/from-oc/scan")
    .internal()
    .auth(Auth::root())
    .tags(&["assets"])
    .summary("Scan OpenCode assets for migration")
    .description("扫描 ~/.config/opencode 及项目级 .opencode 目录中的可迁移资产，返回待复制项、冲突项、缺失项等扫描结果")
    .returns(Response::json::<AssetsFromOcScanResponse200>(200, "AssetScanResponse", "扫描结果"));
