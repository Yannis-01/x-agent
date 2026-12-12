//! Collect the contracts linked into a host without starting its plugins.
use crate::{Contract, Version};
use std::io;

impl Version {
    pub(super) fn validate_plugin_routes(self) -> serde_json::Result<()> {
        for route in SDK_ROUTES.iter().filter(|r| r.0 == self) {
            route.validate().map_err(|err| {
                crate::schemas::invalid(format!("invalid SDK operation {}: {err}", route.1.id))
            })?;
        }
        Ok(())
    }

    /// Version prefix prepended to the operation path when mounting.
    pub const fn prefix(self) -> &'static str {
        match self {
            Self::V1 => "/api/v1",
            Self::V2 => "/api/v2",
        }
    }
}

/// One link-time declaration contributed by a plugin.
#[doc(hidden)]
pub struct RouteDeclaration(pub Version, pub Contract);

#[doc(hidden)]
#[linkme::distributed_slice]
pub static SDK_ROUTES: [RouteDeclaration];

/// Collect a version's declarations in deterministic order across linkers.
pub(super) fn registered_contracts(version: Version) -> Vec<&'static Contract> {
    let mut contracts: Vec<_> = SDK_ROUTES
        .iter()
        .filter(|entry| entry.0 == version)
        .map(|entry| &entry.1)
        .collect();
    contracts.sort_by_key(|c| (c.id, c.method, c.path));
    contracts
}

/// Validate the method and template accepted by the host's access middleware and router.
pub fn validate_http_route(method: &str, path: &str) -> io::Result<()> {
    if !matches!(method, "GET" | "HEAD" | "POST" | "PUT" | "PATCH" | "DELETE")
        || !path.starts_with('/')
        || path.contains(['?', '#'])
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "unsupported plugin HTTP method or path",
        ));
    }
    matchit::Router::new()
        .insert(path, ())
        .map_err(io::Error::other)
}

impl RouteDeclaration {
    /// Check this declaration before exporting it or mounting its handler.
    pub fn validate(&self) -> io::Result<()> {
        match (self.0, self.1.visibility) {
            (_, "public") | (Version::V2, "internal") => {
                validate_http_route(self.1.method, self.1.path)
            }
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "unsupported SDK route visibility for this API version",
            )),
        }
    }
}

/// Declare a contract at the same call site that registers its handler.
/// The static is emitted even if the plugin has not run. An enclosing Rust
/// `#[cfg]` applies to both the declaration and its runtime registration.
#[macro_export]
macro_rules! sdk_route {
    ($operation:path $(,)?) => {
        $crate::sdk_route!(@register $crate::RouteDeclaration($operation.version, $operation.operation))
    };
    ($version:ident, $operation:path $(,)?) => {
        $crate::sdk_route!(@register $operation.at_version($crate::Version::$version))
    };
    (@register $declaration:expr) => {{
        #[$crate::linkme::distributed_slice($crate::SDK_ROUTES)]
        #[linkme(crate = $crate::linkme)]
        static ROUTE: $crate::RouteDeclaration = $declaration;
        &ROUTE
    }};
}
