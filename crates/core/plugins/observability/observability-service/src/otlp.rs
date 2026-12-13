//! 校验 OTLP 导出目标与凭据。只有显式指定端点时才加载采样率与令牌。

use crate::env_access::{BEARER, ENDPOINT, ENVIRONMENT, SAMPLE_PERCENT};
use http::Uri;
use std::{env, net::IpAddr};
use tonic::metadata::{Ascii, MetadataValue};
use zeroize::Zeroizing;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InvalidOtlpConfiguration;

/// 已校验的导出配置。拒绝错误配置时不返回地址或凭据。
pub struct OtlpConfiguration {
    endpoint: Uri,
    sampling_ratio: f64,
    authorization: Option<MetadataValue<Ascii>>,
}

impl OtlpConfiguration {
    pub fn from_environment() -> Result<Option<Self>, InvalidOtlpConfiguration> {
        Self::read(|name| ENVIRONMENT.var(name))
    }

    /// 使用指定端点和默认采样率，不从进程环境继承凭据。
    pub fn from_endpoint(endpoint: &str) -> Result<Self, InvalidOtlpConfiguration> {
        let endpoint: Uri = endpoint.parse().map_err(|_| InvalidOtlpConfiguration)?;
        let authority = endpoint.authority().ok_or(InvalidOtlpConfiguration)?;
        if authority.as_str().contains('@')
            || endpoint.query().is_some()
            || !matches!(endpoint.path(), "" | "/")
        {
            return Err(InvalidOtlpConfiguration);
        }
        let host = authority.host();
        if host.is_empty()
            || (authority.as_str() != host && endpoint.port_u16().is_none_or(|port| port == 0))
        {
            return Err(InvalidOtlpConfiguration);
        }
        match endpoint.scheme_str() {
            Some("https") => {}
            Some("http") if loopback(host) => {}
            _ => return Err(InvalidOtlpConfiguration),
        }
        Ok(Self {
            endpoint,
            sampling_ratio: 1.0,
            authorization: None,
        })
    }

    fn read(
        read: impl Fn(&str) -> Result<String, env::VarError>,
    ) -> Result<Option<Self>, InvalidOtlpConfiguration> {
        let Some(endpoint) = read_optional(&read, ENDPOINT)? else {
            return Ok(None);
        };
        let mut config = Self::from_endpoint(&endpoint)?;
        if let Some(value) = read_optional(&read, SAMPLE_PERCENT)? {
            let sample = value.parse::<u8>().map_err(|_| InvalidOtlpConfiguration)?;
            if sample > 100 {
                return Err(InvalidOtlpConfiguration);
            }
            config.sampling_ratio = f64::from(sample) / 100.0;
        }
        let tls = config.endpoint.scheme_str() == Some("https");
        config.authorization = read_optional(&read, BEARER)?
            .map(Zeroizing::new)
            .map(|token| authorization(token.as_str(), tls))
            .transpose()?;
        Ok(Some(config))
    }

    /// 将校验后的端点、采样率与敏感授权头交给传输层。
    pub fn into_parts(self) -> (Uri, f64, Option<MetadataValue<Ascii>>) {
        (self.endpoint, self.sampling_ratio, self.authorization)
    }
}

fn read_optional(
    read: &impl Fn(&str) -> Result<String, env::VarError>,
    key: &str,
) -> Result<Option<String>, InvalidOtlpConfiguration> {
    match read(key) {
        Ok(value) => Ok(Some(value)),
        Err(env::VarError::NotPresent) => Ok(None),
        Err(env::VarError::NotUnicode(_)) => Err(InvalidOtlpConfiguration),
    }
}

fn loopback(host: &str) -> bool {
    host.trim_matches(['[', ']'])
        .parse::<IpAddr>()
        .is_ok_and(|address| address.is_loopback())
}

fn authorization(token: &str, tls: bool) -> Result<MetadataValue<Ascii>, InvalidOtlpConfiguration> {
    if !tls
        || token.is_empty()
        || token.len() > 4096
        || !token.bytes().all(|b| b.is_ascii_graphic())
    {
        return Err(InvalidOtlpConfiguration);
    }
    let header = Zeroizing::new(format!("Bearer {token}"));
    let mut value: MetadataValue<Ascii> = header.parse().map_err(|_| InvalidOtlpConfiguration)?;
    value.set_sensitive(true);
    Ok(value)
}

#[cfg(test)]
#[path = "../tests/unit/otlp.rs"]
mod tests;
