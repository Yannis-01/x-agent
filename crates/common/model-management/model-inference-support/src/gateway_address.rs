use http::{Uri, uri::Scheme};

use environment_management_contracts::Field;

const ALLOW_INSECURE_HTTP: &str = "CODEAGENT_ALLOW_INSECURE_MODEL_HTTP";
pub const MODEL_GATEWAY_LOG_TARGET: &str = "codeagent_https_model";

environment_management_contracts::declare!(
    "model_gateway_address",
    Field::new(ALLOW_INSECURE_HTTP)
);

/// Plain HTTP is a deployment opt-in for explicitly configured custom gateways.
pub fn allow_insecure_model_http() -> bool {
    ENVIRONMENT
        .var_os(ALLOW_INSECURE_HTTP)
        .is_some_and(|value| value == "1")
}

pub fn parse_gateway_uri(endpoint: &str, allow_http: bool) -> Option<Uri> {
    let uri: Uri = endpoint.parse().ok()?;
    let scheme = uri.scheme()?;
    let authority = uri.authority()?;
    let host = authority.host();
    if scheme != &Scheme::HTTPS && !(allow_http && scheme == &Scheme::HTTP) {
        return None;
    }
    if host.is_empty()
        || authority.as_str().contains('@')
        || (authority.as_str().len() > host.len()
            && !authority.port_u16().is_some_and(|port| port != 0))
        || uri.query().is_some()
        || endpoint.contains('#')
    {
        return None;
    }
    Some(uri)
}

#[cfg(test)]
#[path = "../tests/unit/gateway_address.rs"]
mod tests;
