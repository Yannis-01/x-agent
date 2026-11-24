//! 从部署者显式提供的环境变量读取导出设置。

use axum::http::Uri;
use std::{env, net::IpAddr};
use tonic::metadata::{Ascii, MetadataValue};
use zeroize::Zeroizing;

pub(super) const ENDPOINT: &str = "CODEAGENT_OTLP_ENDPOINT";
pub(super) const SAMPLE_PERCENT: &str = "CODEAGENT_OTLP_SAMPLE_PERCENT";
pub(super) const BEARER: &str = "CODEAGENT_OTLP_BEARER_TOKEN";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct InvalidConfiguration;

pub(super) struct Configuration {
    pub(super) endpoint: Uri,
    pub(super) sampling_ratio: f64,
    pub(super) authorization: Option<MetadataValue<Ascii>>,
}

impl Configuration {
    pub(super) fn read(
        read: impl Fn(&str) -> Result<String, env::VarError>,
    ) -> Result<Option<Self>, InvalidConfiguration> {
        let Some(endpoint) = read_optional(&read, ENDPOINT)? else {
            return Ok(None);
        };
        let endpoint: Uri = endpoint.parse().map_err(|_| InvalidConfiguration)?;
        let authority = endpoint.authority().ok_or(InvalidConfiguration)?;
        if authority.as_str().contains('@')
            || endpoint.query().is_some()
            || !matches!(endpoint.path(), "" | "/")
        {
            return Err(InvalidConfiguration);
        }
        let host = authority.host();
        if host.is_empty()
            || (authority.as_str() != host && endpoint.port_u16().is_none_or(|port| port == 0))
        {
            return Err(InvalidConfiguration);
        }
        let tls = match endpoint.scheme_str() {
            Some("https") => true,
            Some("http") if loopback(host) => false,
            _ => return Err(InvalidConfiguration),
        };
        let sample = read_optional(&read, SAMPLE_PERCENT)?
            .map(|value| value.parse::<u8>().map_err(|_| InvalidConfiguration))
            .transpose()?
            .unwrap_or(100);
        if sample > 100 {
            return Err(InvalidConfiguration);
        }
        let authorization = read_optional(&read, BEARER)?
            .map(Zeroizing::new)
            .map(|token| authorization(token.as_str(), tls))
            .transpose()?;
        Ok(Some(Self {
            endpoint,
            sampling_ratio: f64::from(sample) / 100.0,
            authorization,
        }))
    }
}

pub(super) fn configure<T>(
    read: impl Fn(&str) -> Result<String, env::VarError>,
    build: impl FnOnce(Configuration) -> T,
) -> Result<Option<T>, InvalidConfiguration> {
    Ok(Configuration::read(read)?.map(build))
}

fn read_optional(
    read: &impl Fn(&str) -> Result<String, env::VarError>,
    key: &str,
) -> Result<Option<String>, InvalidConfiguration> {
    match read(key) {
        Ok(value) => Ok(Some(value)),
        Err(env::VarError::NotPresent) => Ok(None),
        Err(env::VarError::NotUnicode(_)) => Err(InvalidConfiguration),
    }
}

fn loopback(host: &str) -> bool {
    host.trim_matches(['[', ']'])
        .parse::<IpAddr>()
        .is_ok_and(|address| address.is_loopback())
}

fn authorization(token: &str, tls: bool) -> Result<MetadataValue<Ascii>, InvalidConfiguration> {
    if !tls
        || token.is_empty()
        || token.len() > 4096
        || !token.bytes().all(|b| b.is_ascii_graphic())
    {
        return Err(InvalidConfiguration);
    }
    let header = Zeroizing::new(format!("Bearer {token}"));
    let mut value: MetadataValue<Ascii> = header.parse().map_err(|_| InvalidConfiguration)?;
    value.set_sensitive(true);
    Ok(value)
}
