use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::config::ConfigUpdateBody;
use core_wire::requests::config::ConfigUpdateQuery;
use core_wire::responses::config::ConfigUpdateResponse200;

pub const CONFIG_UPDATE: SdkContract = SdkContract::v1("config.update")
    .patch("/config")
    .public()
    .auth(Auth::scope("config:write"))
    .query::<ConfigUpdateQuery>()
    .body(Body::required_json::<ConfigUpdateBody>("ConfigPatch"))
    .tags(&["config"])
    .summary("Patch workspace config")
    .description("Updates workspace-level config (writes to <project>/.cac/settings.json) and disposes the workspace instance so the next access reloads from disk. Supports directory/workspace query for workspace-scoped config isolation.")
    .returns(Response::json::<ConfigUpdateResponse200>(200, "ConfigInfo", "Patched workspace config"));
