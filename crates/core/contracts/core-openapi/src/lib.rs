//! Versioned HTTP contracts and OpenAPI 3.1 export.
//!
//! Define wire fields and their `JsonSchema` annotations in `core-wire`. Add
//! the operation's `Contract` to its version/domain module and register it in
//! that module's `CONTRACTS` slice. Referenced components are collected from
//! the Rust types when exporting. Both versions may reuse the same contract.
//!
//! Export with `cargo run -p core-openapi -- v1` or `-- v2`.

mod export;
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
    pub fn contracts(self) -> impl Iterator<Item = &'static Contract> {
        let domains = match self {
            Self::V1 => v1::DOMAINS,
            Self::V2 => v2::DOMAINS,
        };
        domains.iter().flat_map(|domain| domain.iter().copied())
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
