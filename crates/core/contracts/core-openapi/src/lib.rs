//! Versioned HTTP contracts and OpenAPI 3.1 export.
//!
//! Built-in declarations and versioned `sdk_route!` registrations from linked
//! plugins contribute operations. Referenced components come from the Rust DTOs.
//!
//! Run `python3 -B scripts/export_openapi.py` for the SDK snapshots. The
//! standalone `core-openapi` binary exports built-ins without linking a host.

mod export;
mod registration;
mod sdk_contract;
pub use RequestType as Body;
#[doc(hidden)]
pub use linkme;
pub use registration::{RouteDeclaration, SDK_ROUTES, validate_http_route};
pub use sdk_contract::{OperationBuilder, SdkContract, SdkResponse};
mod schemas;
pub mod v1;
pub mod v2;

pub use export::{export_internal_openapi, export_openapi, export_openapi_with_contracts};
pub use schemars::JsonSchema;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Version {
    V1,
    V2,
}

impl Version {
    /// Built-in contracts, excluding routes supplied by mounted plugins.
    pub fn builtin_contracts(self) -> impl Iterator<Item = &'static Contract> {
        v1::DOMAINS
            .iter()
            .chain(v2::DOMAINS)
            .flat_map(|domain| domain.iter().copied())
            .filter(move |declaration| declaration.version == self)
            .map(|declaration| &declaration.operation)
    }

    pub fn contracts(self) -> impl Iterator<Item = &'static Contract> {
        self.builtin_contracts()
            .chain(registration::registered_contracts(self))
    }

    pub fn request_body(self, id: &str) -> Option<RequestBody> {
        self.contracts()
            .find(|contract| contract.id == id)
            .and_then(|contract| contract.requestType.body())
    }
}

/// A reference to a DTO and its schema provider.
#[derive(Clone, Copy, Debug)]
pub struct Schema {
    type_name: fn() -> &'static str,
    derive: fn(bool) -> schemas::DerivedSchema,
}

impl Schema {
    /// References the schema derived from a wire DTO.
    pub const fn of<T: JsonSchema + 'static>() -> Self {
        Self {
            type_name: std::any::type_name::<T>,
            derive: schemas::derive::<T>,
        }
    }

    /// References a DTO that derives `JsonSchema`.
    pub const fn derived<T: JsonSchema + 'static>() -> Self {
        Self::of::<T>()
    }

    /// Keeps a wire type alias while giving it a named OpenAPI component.
    pub const fn for_alias<T: 'static, S: JsonSchema>(_: fn(T) -> S) -> Self {
        Self {
            type_name: std::any::type_name::<T>,
            derive: schemas::derive::<S>,
        }
    }

    pub fn rust_type_name(self) -> &'static str {
        (self.type_name)()
    }
}

#[derive(Clone, Copy, Debug)]
pub enum RequestType {
    Void,
    Json {
        name: &'static str,
        body: RequestBody,
    },
}

impl RequestType {
    pub const fn json<T: JsonSchema + 'static>(name: &'static str, required: bool) -> Self {
        Self::with_schema(name, required, Schema::of::<T>())
    }

    pub const fn with_schema(name: &'static str, required: bool, schema: Schema) -> Self {
        Self::Json {
            name,
            body: RequestBody { required, schema },
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Void => "void",
            Self::Json { name, .. } => name,
        }
    }

    pub const fn body(self) -> Option<RequestBody> {
        match self {
            Self::Void => None,
            Self::Json { body, .. } => Some(body),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Auth {
    pub kind: &'static str,
    pub scope: Option<&'static str>,
}

#[derive(Clone, Copy, Debug)]
pub struct Capability {
    pub resource: &'static str,
    pub action: &'static str,
}

#[derive(Clone, Copy, Debug)]
pub struct Response {
    pub kind: &'static str,
    pub status: u16,
    pub description: &'static str,
    pub schema: Option<Schema>,
}

/// The TypeScript-style HTTP contract and its optional operation description.
#[allow(non_snake_case)]
#[derive(Clone, Copy, Debug)]
pub struct Contract {
    pub id: &'static str,
    pub visibility: &'static str,
    pub clientMethod: Option<&'static str>,
    pub requestType: RequestType,
    pub responseType: &'static str,
    pub method: &'static str,
    pub path: &'static str,
    pub tags: &'static [&'static str],
    pub summary: &'static str,
    pub description: Option<&'static str>,
    pub auth: Auth,
    pub paramsSchema: Option<Schema>,
    pub querySchema: Option<Schema>,
    pub response: Response,
    pub capability: Capability,
}

/// Request-body schema and DTO recorded with the contract.
#[derive(Clone, Copy, Debug)]
pub struct RequestBody {
    pub required: bool,
    pub schema: Schema,
}
