use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::instance::InstanceDisposeQuery;
use core_wire::responses::instance::InstanceDisposeResponse200;

pub const INSTANCE_DISPOSE: Contract = Contract {
    id: "instance.dispose",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "BooleanResponse",
    method: "POST",
    path: "/instance/dispose",
    tags: &["instance"],
    summary: "Dispose current instance",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("instances:write"),
    },
    paramsSchema: None,
    querySchema: Some(Schema::of::<InstanceDisposeQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "Instance disposed",
        schema: Some(Schema::for_alias::<InstanceDisposeResponse200, _>(
            core_wire::responses::instance::BooleanResponseSchema,
        )),
    },
    capability: Capability {
        resource: "instance",
        action: "dispose",
    },
};
