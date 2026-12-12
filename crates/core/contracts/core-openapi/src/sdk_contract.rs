//! Versioned SDK operation declarations for built-ins and plugin routes.
use crate::{Auth, Capability, Contract, JsonSchema, RequestType, Response, Schema, Version};
use std::ops::Deref;

/// A complete operation, including the API version used for export and routing.
#[derive(Clone, Copy, Debug)]
pub struct SdkContract {
    /// API version of this operation.
    pub version: Version,
    /// Operation metadata shared with existing consumers and the exporter.
    pub operation: Contract,
}

impl SdkContract {
    /// Start a v1 operation with its SDK operation ID.
    pub const fn v1(id: &'static str) -> OperationBuilder {
        OperationBuilder::new(Version::V1, id)
    }

    /// Start a v2 operation with its SDK operation ID.
    pub const fn v2(id: &'static str) -> OperationBuilder {
        OperationBuilder::new(Version::V2, id)
    }

    /// Prevent a legacy registration from mounting a versioned operation under a different prefix.
    #[doc(hidden)]
    pub const fn at_version(self, version: Version) -> crate::RouteDeclaration {
        assert!(
            matches!(
                (self.version, version),
                (Version::V1, Version::V1) | (Version::V2, Version::V2)
            ),
            "SDK route version mismatch"
        );
        crate::RouteDeclaration(self.version, self.operation)
    }
}

impl Deref for SdkContract {
    type Target = Contract;

    fn deref(&self) -> &Contract {
        &self.operation
    }
}

impl Contract {
    /// Bind a legacy unversioned contract to a version at its registration site.
    #[doc(hidden)]
    pub const fn at_version(self, version: Version) -> crate::RouteDeclaration {
        crate::RouteDeclaration(version, self)
    }
}

/// Const builder for SDK operation metadata. Finish a declaration with `returns`.
pub struct OperationBuilder {
    version: Version,
    id: &'static str,
    route: Option<(&'static str, &'static str)>,
    visibility: Option<&'static str>,
    auth: Option<Auth>,
    body: RequestType,
    params: Option<Schema>,
    query: Option<Schema>,
    capability: Option<Capability>,
    tags: &'static [&'static str],
    client_method: Option<&'static str>,
    summary: Option<&'static str>,
    description: Option<&'static str>,
}

macro_rules! route_methods {
    ($($name:ident => $method:literal),+ $(,)?) => {
        $(
            #[doc = concat!("Declare a ", $method, " route with an unversioned path template.")]
            pub const fn $name(mut self, path: &'static str) -> Self {
                self.route = Some(($method, path));
                self
            }
        )+
    };
}

impl OperationBuilder {
    const fn new(version: Version, id: &'static str) -> Self {
        Self {
            version,
            id,
            route: None,
            visibility: None,
            auth: None,
            body: RequestType::Void,
            params: None,
            query: None,
            capability: None,
            tags: &[],
            client_method: None,
            summary: None,
            description: None,
        }
    }

    route_methods!(get => "GET", head => "HEAD", post => "POST", put => "PUT",
        patch => "PATCH", delete => "DELETE");

    /// Include the operation in the public SDK.
    pub const fn public(mut self) -> Self {
        self.visibility = Some("public");
        self
    }

    /// Include the operation in the internal v2 catalog.
    pub const fn internal(mut self) -> Self {
        assert!(
            matches!(self.version, Version::V2),
            "internal SDK routes require v2"
        );
        self.visibility = Some("internal");
        self
    }

    /// Select the authorization policy independently of SDK visibility.
    pub const fn auth(mut self, auth: Auth) -> Self {
        self.auth = Some(auth);
        self
    }

    /// Declare the schema of the path parameters.
    pub const fn path_params<T: JsonSchema + 'static>(self) -> Self {
        self.path_schema(Schema::of::<T>())
    }

    /// Supply a schema with an explicit provider for path parameters.
    pub const fn path_schema(mut self, schema: Schema) -> Self {
        self.params = Some(schema);
        self
    }

    /// Declare the schema of the query parameters.
    pub const fn query<T: JsonSchema + 'static>(self) -> Self {
        self.query_schema(Schema::of::<T>())
    }

    /// Supply a schema with an explicit provider for query parameters.
    pub const fn query_schema(mut self, schema: Schema) -> Self {
        self.query = Some(schema);
        self
    }

    /// Set the request body independently of path and query parameters.
    pub const fn body(mut self, body: RequestType) -> Self {
        self.body = body;
        self
    }

    /// Set all OpenAPI tags in order.
    pub const fn tags(mut self, tags: &'static [&'static str]) -> Self {
        self.tags = tags;
        self
    }

    /// Override the capability derived from the first dot in the SDK ID.
    pub const fn capability(mut self, resource: &'static str, action: &'static str) -> Self {
        self.capability = Some(Capability { resource, action });
        self
    }

    /// Preserve a client method name that differs from the generated default.
    pub const fn client_method(mut self, name: &'static str) -> Self {
        self.client_method = Some(name);
        self
    }

    /// Set the OpenAPI operation summary.
    pub const fn summary(mut self, summary: &'static str) -> Self {
        self.summary = Some(summary);
        self
    }

    /// Set the optional detailed OpenAPI description.
    pub const fn description(mut self, description: &'static str) -> Self {
        self.description = Some(description);
        self
    }

    /// Finish a declaration with its named SDK response and wire schema.
    pub const fn returns(self, response: SdkResponse) -> SdkContract {
        let (method, path) = self.route.expect("SDK operation requires a route");
        let capability = match self.capability {
            Some(capability) => capability,
            None => capability_from_id(self.id),
        };
        SdkContract {
            version: self.version,
            operation: Contract {
                id: self.id,
                visibility: self
                    .visibility
                    .expect("SDK operation requires explicit visibility"),
                clientMethod: self.client_method,
                requestType: self.body,
                responseType: response.name,
                method,
                path,
                tags: self.tags,
                summary: self.summary.expect("SDK operation requires a summary"),
                description: self.description,
                auth: self.auth.expect("SDK operation requires an auth policy"),
                paramsSchema: self.params,
                querySchema: self.query,
                response: response.wire,
                capability,
            },
        }
    }
}

const fn capability_from_id(id: &'static str) -> Capability {
    let mut i = 0;
    while i < id.len() {
        if id.as_bytes()[i] == b'.' && i > 0 && i + 1 < id.len() {
            let (resource, suffix) = id.split_at(i);
            return Capability {
                resource,
                action: suffix.split_at(1).1,
            };
        }
        i += 1;
    }
    panic!("set an explicit capability for an SDK ID without a resource and action")
}

/// Response type name alongside its HTTP representation.
pub struct SdkResponse {
    name: &'static str,
    wire: Response,
}

impl Response {
    /// A JSON response whose schema comes from its DTO.
    pub const fn json<T: JsonSchema + 'static>(
        status: u16,
        name: &'static str,
        description: &'static str,
    ) -> SdkResponse {
        Self::json_schema(status, name, description, Schema::of::<T>())
    }

    /// A JSON response with an explicit schema (including named array aliases).
    pub const fn json_schema(
        status: u16,
        name: &'static str,
        description: &'static str,
        schema: Schema,
    ) -> SdkResponse {
        SdkResponse {
            name,
            wire: Self {
                kind: "json",
                status,
                description,
                schema: Some(schema),
            },
        }
    }

    /// A stream of events whose schema comes from its event DTO.
    pub const fn sse<T: JsonSchema + 'static>(
        status: u16,
        name: &'static str,
        description: &'static str,
    ) -> SdkResponse {
        Self::sse_schema(status, name, description, Schema::of::<T>())
    }

    /// A stream of events with an explicit event schema.
    pub const fn sse_schema(
        status: u16,
        name: &'static str,
        description: &'static str,
        schema: Schema,
    ) -> SdkResponse {
        SdkResponse {
            name,
            wire: Self {
                kind: "sse",
                status,
                description,
                schema: Some(schema),
            },
        }
    }

    /// A response with no advertised content schema, preserving the SDK response kind.
    pub const fn without_schema(
        kind: &'static str,
        status: u16,
        name: &'static str,
        description: &'static str,
    ) -> SdkResponse {
        SdkResponse {
            name,
            wire: Self {
                kind,
                status,
                description,
                schema: None,
            },
        }
    }
}

impl RequestType {
    /// A required JSON request body.
    pub const fn required_json<T: JsonSchema + 'static>(name: &'static str) -> Self {
        Self::json::<T>(name, true)
    }

    /// An optional JSON request body.
    pub const fn optional_json<T: JsonSchema + 'static>(name: &'static str) -> Self {
        Self::json::<T>(name, false)
    }
}

impl Auth {
    /// Allow unauthenticated requests.
    pub const fn public() -> Self {
        Self {
            kind: "public",
            scope: None,
        }
    }

    /// Require root authorization.
    pub const fn root() -> Self {
        Self {
            kind: "root",
            scope: None,
        }
    }

    /// Require internal authorization.
    pub const fn internal() -> Self {
        Self {
            kind: "internal",
            scope: None,
        }
    }

    /// Require the specified authorization scope.
    pub const fn scope(scope: &'static str) -> Self {
        Self {
            kind: "scope",
            scope: Some(scope),
        }
    }
}
