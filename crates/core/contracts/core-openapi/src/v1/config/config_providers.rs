use crate::{Auth, Response, SdkContract};
use core_wire::requests::config::ConfigProvidersQuery;
use core_wire::responses::config::ConfigProvidersResponse200;

pub const CONFIG_PROVIDERS: SdkContract = SdkContract::v1("config.providers")
    .get("/config/providers")
    .public()
    .auth(Auth::scope("providers:read"))
    .query::<ConfigProvidersQuery>()
    .tags(&["config"])
    .summary("Get provider config summary")
    .returns(Response::json::<ConfigProvidersResponse200>(
        200,
        "ProviderConfigProvidersResult",
        "Provider config summary",
    ));
