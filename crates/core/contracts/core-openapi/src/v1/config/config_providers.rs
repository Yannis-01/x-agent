use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::config::ConfigProvidersQuery;
use core_wire::responses::config::ConfigProvidersResponse200;

pub const CONFIG_PROVIDERS: Contract = Contract {
    id: "config.providers",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "ProviderConfigProvidersResult",
    method: "GET",
    path: "/config/providers",
    tags: &["config"],
    summary: "Get provider config summary",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("providers:read"),
    },
    paramsSchema: None,
    querySchema: Some(Schema::derived::<ConfigProvidersQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "Provider config summary",
        schema: Some(Schema::derived::<ConfigProvidersResponse200>()),
    },
    capability: Capability {
        resource: "config",
        action: "providers",
    },
};
