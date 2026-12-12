use crate::{Auth, Response, SdkContract};
use core_wire::responses::config::ConfigValidationResponse200;

/// `GET /config/validation` — Get settings validation errors.
pub const CONFIG_VALIDATION: SdkContract = SdkContract::v2("config.validation")
    .get("/config/validation")
    .internal()
    .auth(Auth::root())
    .tags(&["config"])
    .summary("Get settings validation errors")
    .description("Returns validation errors found in settings files at server startup. Invalid files are skipped entirely — errors are informational, not blocking. TUI clients use this to show a settings error dialog before rendering the REPL.")
    .returns(Response::json::<ConfigValidationResponse200>(200, "SettingsValidationResponse", "Settings validation result"));
