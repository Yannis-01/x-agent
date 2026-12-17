//! Resolve one authentication scheme per target. Never include values in diagnostics.
use super::{ConfigError, MAX_HEADER_BYTES, parse_headers, read_local, transport_header};
use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderName, HeaderValue};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub(super) enum Auth {
    None {},
    Basic {
        username: String,
        password: Option<String>,
        password_env: Option<String>,
        password_file: Option<String>,
    },
    Bearer {
        token: Option<String>,
        token_env: Option<String>,
        token_file: Option<String>,
    },
    ApiKey {
        header: String,
        key: Option<String>,
        key_env: Option<String>,
        key_file: Option<String>,
    },
    HeadersFile {
        file: String,
    },
}

fn secret(
    inline: Option<String>,
    env: Option<String>,
    file: Option<String>,
    lookup: &impl Fn(&str) -> Result<String, ConfigError>,
) -> Result<String, ConfigError> {
    let value = match (inline, env, file) {
        (Some(value), None, None) => value,
        (None, Some(name), None) => lookup(&name)?,
        (None, None, Some(path)) => {
            let mut raw = read_local(&path, MAX_HEADER_BYTES)?;
            if raw.last() == Some(&b'\n') {
                raw.pop();
                if raw.last() == Some(&b'\r') {
                    raw.pop();
                }
            }
            String::from_utf8(raw).map_err(|_| ConfigError)?
        }
        _ => return Err(ConfigError),
    };
    if value.trim().is_empty()
        || value.len() > MAX_HEADER_BYTES
        || value.chars().any(char::is_control)
    {
        return Err(ConfigError);
    }
    Ok(value)
}

impl Auth {
    pub(super) fn resolve(
        self,
        lookup: &impl Fn(&str) -> Result<String, ConfigError>,
    ) -> Result<HeaderMap, ConfigError> {
        let (name, raw) = match self {
            Self::None {} => return Ok(HeaderMap::new()),
            Self::HeadersFile { file } => {
                let headers = parse_headers(&read_local(&file, MAX_HEADER_BYTES)?)?;
                if headers.is_empty()
                    || headers
                        .values()
                        .any(|v| v.as_bytes().iter().all(u8::is_ascii_whitespace))
                {
                    return Err(ConfigError);
                }
                return Ok(headers);
            }
            Self::Basic {
                username,
                password,
                password_env,
                password_file,
            } => {
                if username.trim().is_empty()
                    || username.len() > MAX_HEADER_BYTES
                    || username.contains(':')
                    || username.chars().any(char::is_control)
                {
                    return Err(ConfigError);
                }
                let password = secret(password, password_env, password_file, lookup)?;
                let encoded = STANDARD.encode(format!("{username}:{password}"));
                (AUTHORIZATION, format!("Basic {encoded}"))
            }
            Self::Bearer {
                token,
                token_env,
                token_file,
            } => {
                let token = secret(token, token_env, token_file, lookup)?;
                if !token.bytes().all(|b| b.is_ascii_graphic()) {
                    return Err(ConfigError);
                }
                (AUTHORIZATION, format!("Bearer {token}"))
            }
            Self::ApiKey {
                header,
                key,
                key_env,
                key_file,
            } => {
                let name = HeaderName::from_bytes(header.as_bytes()).map_err(|_| ConfigError)?;
                if transport_header(&name) {
                    return Err(ConfigError);
                }
                (name, secret(key, key_env, key_file, lookup)?)
            }
        };
        if name.as_str().len() + raw.len() > MAX_HEADER_BYTES {
            return Err(ConfigError);
        }
        let mut value = HeaderValue::from_str(&raw).map_err(|_| ConfigError)?;
        value.set_sensitive(true);
        let mut headers = HeaderMap::new();
        headers.insert(name, value);
        Ok(headers)
    }
}
