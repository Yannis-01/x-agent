//! HTTP hooks use approved URLs, bounded bodies and DNS pinning; redirects never bypass policy.
use futures_util::StreamExt;
use hook_management_contracts::*;
use reqwest::{Client, Url};
use std::{
    collections::BTreeMap,
    net::{IpAddr, SocketAddr},
    time::Duration,
};
const OUTPUT_LIMIT: usize = 1024 * 1024;
const MAX_REDIRECTS: usize = 5;
pub(crate) async fn execute(
    host: &dyn HookHost,
    call: &HookInvocation,
) -> Result<HookRawOutput, HookError> {
    let HookHandler::Http {
        url,
        method,
        headers,
        allowed_env_vars,
    } = &call.definition.handler
    else {
        unreachable!()
    };
    let mut url =
        Url::parse(url).map_err(|_| HookError::Invalid("invalid HTTP hook URL".into()))?;
    let mut variables = host.http_environment(call).await?;
    if let Some(allowed) = allowed_env_vars {
        variables.retain(|key, _| allowed.contains(key));
    }
    let headers = headers
        .iter()
        .map(|(key, value)| Ok((key.clone(), expand(value, &variables)?)))
        .collect::<Result<BTreeMap<_, _>, HookError>>()?;
    let method = reqwest::Method::from_bytes(method.as_deref().unwrap_or("POST").as_bytes())
        .map_err(|_| HookError::Invalid("invalid HTTP method".into()))?;
    for hop in 0..=MAX_REDIRECTS {
        if !matches!(url.scheme(), "http" | "https")
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return Err(HookError::Denied(
                "HTTP URL scheme or embedded credentials rejected".into(),
            ));
        }
        let hostname = url
            .host_str()
            .ok_or_else(|| HookError::Invalid("missing HTTP hostname".into()))?;
        let port = url
            .port_or_known_default()
            .ok_or_else(|| HookError::Invalid("missing HTTP port".into()))?;
        let lookup_hostname = hostname.trim_start_matches('[').trim_end_matches(']');
        let addresses: Vec<SocketAddr> = tokio::net::lookup_host((lookup_hostname, port))
            .await
            .map_err(|_| HookError::Execution("HTTP DNS resolution failed".into()))?
            .collect();
        if addresses.is_empty() {
            return Err(HookError::Execution("empty HTTP DNS response".into()));
        }
        let ips: Vec<IpAddr> = addresses.iter().map(SocketAddr::ip).collect();
        if ips.iter().any(|ip| !public_or_loopback(*ip)) {
            return Err(HookError::Denied("invalid HTTP destination address".into()));
        }
        host.authorize_http(call, url.as_str(), &ips).await?;
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .resolve_to_addrs(hostname, &addresses)
            .build()
            .map_err(|_| HookError::Execution("HTTP client initialization failed".into()))?;
        let mut request = client
            .request(method.clone(), url.clone())
            .json(&call.request.input);
        for (name, value) in &headers {
            request = request.header(name, value);
        }
        let response = request
            .send()
            .await
            .map_err(|_| HookError::Execution("HTTP hook request failed".into()))?;
        if response.status().is_redirection() {
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| HookError::Execution("HTTP redirect lacks location".into()))?;
            let next = url
                .join(location)
                .map_err(|_| HookError::Execution("invalid HTTP redirect".into()))?;
            // Avoid sending custom authorization headers/body to another origin or downgrading TLS.
            if next.origin() != url.origin() {
                return Err(HookError::Denied(
                    "cross-origin HTTP redirect rejected".into(),
                ));
            }
            if hop == MAX_REDIRECTS {
                return Err(HookError::Execution("HTTP redirect limit exceeded".into()));
            }
            url = next;
            continue;
        }
        if !response.status().is_success() {
            return Err(HookError::Execution(format!(
                "HTTP hook status {}",
                response.status().as_u16()
            )));
        }
        if response
            .content_length()
            .is_some_and(|size| size > OUTPUT_LIMIT as u64)
        {
            return Err(HookError::Execution("HTTP output limit exceeded".into()));
        }
        let mut stream = response.bytes_stream();
        let mut bytes = Vec::new();
        while let Some(chunk) = stream.next().await {
            let chunk =
                chunk.map_err(|_| HookError::Execution("HTTP response read failed".into()))?;
            if bytes.len() + chunk.len() > OUTPUT_LIMIT {
                return Err(HookError::Execution("HTTP output limit exceeded".into()));
            }
            bytes.extend_from_slice(&chunk);
        }
        let document = response_document(&bytes)?;
        let stdout = document.to_string();
        return Ok(HookRawOutput {
            exit_code: 0,
            stdout,
            stderr: String::new(),
            environment_script: None,
        });
    }
    unreachable!()
}
fn expand(value: &str, variables: &BTreeMap<String, String>) -> Result<String, HookError> {
    let mut expanded = String::new();
    let mut chars = value.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '$' {
            expanded.push(ch);
            continue;
        }
        let braces = chars.peek() == Some(&'{');
        if braces {
            chars.next();
        }
        let mut name = String::new();
        while chars
            .peek()
            .is_some_and(|c| c.is_ascii_alphanumeric() || *c == '_')
        {
            name.push(chars.next().unwrap());
        }
        if name.is_empty() {
            return Err(HookError::Invalid(
                "invalid header environment reference".into(),
            ));
        }
        if braces && chars.next() != Some('}') {
            return Err(HookError::Invalid(
                "invalid header environment reference".into(),
            ));
        }
        expanded.push_str(
            variables.get(&name).ok_or_else(|| {
                HookError::Denied("HTTP environment variable not approved".into())
            })?,
        );
    }
    if expanded.chars().any(char::is_control) {
        return Err(HookError::Denied(
            "HTTP header control character rejected".into(),
        ));
    }
    Ok(expanded)
}

fn public_or_loopback(ip: IpAddr) -> bool {
    if ip.is_loopback() {
        return true;
    }
    match ip {
        IpAddr::V4(ip) => {
            !(ip.is_private()
                || ip.is_link_local()
                || ip.is_unspecified()
                || ip.is_multicast()
                || ip.is_broadcast()
                || ip.is_documentation()
                || ip.octets()[0] == 0)
        }
        IpAddr::V6(ip) => ip
            .to_ipv4_mapped()
            .map(|ip| public_or_loopback(IpAddr::V4(ip)))
            .unwrap_or_else(|| {
                let segment = ip.segments()[0];
                !(ip.is_unspecified()
                    || ip.is_multicast()
                    || segment & 0xfe00 == 0xfc00
                    || segment & 0xffc0 == 0xfe80)
            }),
    }
}

// Prefer a complete JSON response, retaining the original final-line protocol for compatibility.
fn response_document(bytes: &[u8]) -> Result<serde_json::Value, HookError> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| HookError::Execution("HTTP output is not UTF-8".into()))?;
    serde_json::from_str(text)
        .or_else(|_| {
            serde_json::from_str(
                text.lines()
                    .rev()
                    .find(|line| !line.trim().is_empty())
                    .unwrap_or(""),
            )
        })
        .map_err(|_| HookError::Execution("HTTP output is not valid JSON".into()))
}
#[cfg(test)]
#[path = "../tests/unit/http.rs"]
mod tests;
