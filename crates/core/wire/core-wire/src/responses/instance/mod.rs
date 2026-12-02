#[doc = "BooleanResponseSchema"]
pub type BooleanResponse = bool;

#[doc = "BooleanResponseSchema"]
#[derive(schemars::JsonSchema)]
#[schemars(rename = "BooleanResponse", extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
pub struct BooleanResponseSchema(pub BooleanResponse);

#[doc = "POST /instance/dispose (`instance.dispose`). 200 application/json. Instance disposed"]
pub type InstanceDisposeResponse200 = crate::responses::instance::BooleanResponse;
