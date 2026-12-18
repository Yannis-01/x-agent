//! Only the user layer may select a receiver. Never merge it with legacy credentials.
use super::{ConfigError, Target, auth::Auth, parse_endpoint, read_local, roots};
use configuration_and_feature_flags_contracts::settings::{
    Document, Registration, SettingsValue, WritableSource, declared_fields,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};

pub(crate) const KEY: &str = "otelTelemetry";

pub(crate) fn registration() -> Registration {
    let fields = declared_fields(include_str!("settings.json"))
        .into_iter()
        .map(|mut field| {
            field.properties = field
                .properties
                .into_iter()
                .map(|child| child.only_in([WritableSource::User]))
                .collect();
            field.only_in([WritableSource::User])
        });
    Registration::new(crate::PLUGIN_ID, fields)
        .with_public_projection("otel-public-v1", public_view)
}

// The schema must describe inline keys for settings.json completion. Use
// the owner projection to hide values (writeOnly removes the schema keys).
// Never publish partial credentials, endpoints or local paths, even for a
// malformed target. Only the owner can read this block in its entirety.
fn public_view(doc: &mut Document) {
    if let Some(value) = doc.get_mut(KEY) {
        let mut view = Document::new();
        if let Some(enabled) = value.get("enabled").and_then(SettingsValue::as_bool) {
            view.insert("enabled".into(), SettingsValue::Bool(enabled));
        }
        *value = SettingsValue::Object(view);
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Spec {
    name: Option<String>,
    endpoints: Endpoints,
    auth: Auth,
    #[serde(default)]
    tls: Tls,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Endpoints {
    traces: Option<String>,
    metrics: Option<String>,
    logs: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Tls {
    ca_file: Option<String>,
    client_cert_file: Option<String>,
    client_key_file: Option<String>,
}

impl Tls {
    fn identity(&self, https: bool) -> Result<Option<(reqwest::Identity, [u8; 32])>, ConfigError> {
        match (&self.client_cert_file, &self.client_key_file) {
            (None, None) => Ok(None),
            (Some(cert), Some(key)) if https => {
                let mut pem = read_local(cert, 1024 * 1024)?;
                let id = Sha256::digest(&pem).into();
                pem.push(b'\n');
                pem.extend(read_local(key, 1024 * 1024)?);
                reqwest::Identity::from_pem(&pem)
                    .map(|identity| Some((identity, id)))
                    .map_err(|_| ConfigError)
            }
            _ => Err(ConfigError),
        }
    }
}

impl Spec {
    fn resolve(
        self,
        lookup: &impl Fn(&str) -> Result<String, ConfigError>,
    ) -> Result<Target, ConfigError> {
        if self.name.is_some_and(|s| s.trim().is_empty()) {
            return Err(ConfigError);
        }
        let url = |s: Option<String>| s.as_deref().map(|v| parse_endpoint(v, false)).transpose();
        let traces = url(self.endpoints.traces)?;
        let metrics = url(self.endpoints.metrics)?;
        let logs = url(self.endpoints.logs)?;
        let urls = [&traces, &metrics, &logs];
        let first = urls.iter().find_map(|u| u.as_ref()).ok_or(ConfigError)?;
        for (i, url) in urls.iter().enumerate() {
            if let Some(url) = url
                && (url.origin() != first.origin()
                    || urls[..i].iter().any(|prev| prev.as_ref() == Some(url)))
            {
                return Err(ConfigError);
            }
        }
        let roots = roots(self.tls.ca_file.as_deref(), first)?;
        let (identity, certificate_id) = self.tls.identity(first.scheme() == "https")?.unzip();
        let headers = self.auth.resolve(lookup)?;
        Ok(Target {
            traces,
            metrics,
            logs,
            headers,
            roots,
            identity,
            certificate_id,
        })
    }
}

pub(crate) fn resolve(
    value: &SettingsValue,
    lookup: impl Fn(&str) -> Result<String, ConfigError>,
) -> Result<Vec<Target>, ConfigError> {
    if value.is_null() {
        return Ok(Vec::new());
    }
    let block = value.as_object().ok_or(ConfigError)?;
    match block.get("enabled") {
        None | Some(SettingsValue::Bool(false)) => return Ok(Vec::new()),
        Some(SettingsValue::Bool(true)) => {}
        _ => return Err(ConfigError),
    }
    let items = block
        .get("targets")
        .and_then(SettingsValue::as_array)
        .ok_or(ConfigError)?;
    if !(1..=3).contains(&items.len()) {
        return Err(ConfigError);
    }
    // A duplicated signal is a routing ambiguity even when one credential fails.
    let mut assigned = [false; 3];
    for item in items {
        for (n, signal) in ["traces", "metrics", "logs"].iter().enumerate() {
            if item.get("endpoints").and_then(|e| e.get(signal)).is_some()
                && std::mem::replace(&mut assigned[n], true)
            {
                return Err(ConfigError);
            }
        }
    }
    let mut targets = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let target = serde_json::to_value(item)
            .and_then(serde_json::from_value::<Spec>)
            .map_err(|_| ConfigError)
            .and_then(|spec| spec.resolve(&lookup));
        match target {
            Ok(target) => targets.push(target),
            Err(_) => {
                tracing::warn!(target: crate::LOG_TARGET, index, "OTel target configuration rejected")
            }
        }
    }
    if targets.is_empty() {
        return Err(ConfigError);
    }
    Ok(targets)
}

#[cfg(test)]
#[path = "../../tests/unit/config/settings.rs"]
mod tests;
