//! Provider-scoped options for the built-in JSON encoders. Merge before request
//! hooks and the final send gate so validation and transmission see the same bytes.
use crate::env_access;
use core_contracts::{CallContext, ErrorCategory};
use model_providers_contracts::model_defaults::RequestExtensions;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

type Fields = Map<String, Value>;

pub(super) fn update_digest(options: &RequestExtensions, digest: &mut Sha256) {
    if !options.body.is_empty() || options.metadata_passthrough {
        digest.update(b"\0request-extensions-v1\0");
        digest.update([
            options.allow_environment as u8,
            options.metadata_passthrough as u8,
        ]);
        digest.update(serde_json::to_vec(&options.body).expect("JSON object"));
        if options.metadata_passthrough {
            digest.update(serde_json::to_vec(&options.metadata).expect("JSON object"));
        }
    }
}

fn normalized(key: &str) -> String {
    key.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn reserved(key: &str) -> bool {
    matches!(
        key,
        "" | "model"
            | "modelid"
            | "provider"
            | "providerid"
            | "messages"
            | "input"
            | "prompt"
            | "system"
            | "instructions"
            | "tools"
            | "toolchoice"
            | "paralleltoolcalls"
            | "functions"
            | "functioncall"
            | "stream"
            | "streamoptions"
            | "responseformat"
            | "outputformat"
            | "text"
            | "maxtokens"
            | "maxoutputtokens"
            | "maxcompletiontokens"
            | "maxinputtokens"
            | "taskbudget"
            | "budget"
            | "temperature"
            | "topp"
            | "stop"
            | "thinking"
            | "enablethinking"
            | "reasoning"
            | "reasoningeffort"
            | "metadata"
            | "store"
            | "background"
            | "previousresponseid"
            | "conversation"
            | "truncation"
            | "cachecontrol"
            | "promptcachekey"
            | "promptcacheretention"
            | "servicetier"
            | "safetyidentifier"
            | "user"
            | "userid"
            | "accountid"
            | "accountuuid"
            | "deviceid"
            | "sessionid"
            | "workspaceid"
            | "subjectid"
            | "organizationid"
            | "organization"
            | "projectid"
            | "tenantid"
            | "requestid"
            | "traceid"
            | "headers"
            | "baseurl"
            | "apibaseurl"
    )
}

fn sensitive(key: &str, value: &Value) -> bool {
    [
        "apikey",
        "accesskey",
        "authkey",
        "bearer",
        "authorization",
        "credential",
        "password",
        "secret",
        "cookie",
        "token",
        "privatekey",
    ]
    .iter()
    .any(|word| key.contains(word))
        || match value {
            Value::Object(map) => map.iter().any(|(name, v)| sensitive(&normalized(name), v)),
            Value::Array(items) => items.iter().any(|v| sensitive("", v)),
            Value::String(text) => text
                .trim_start()
                .to_ascii_lowercase()
                .starts_with("bearer "),
            _ => false,
        }
}

fn merge(fields: &Fields, environment: Option<String>, body: bool) -> Fields {
    let mut values = environment
        .as_deref()
        .and_then(|raw| serde_json::from_str::<Fields>(raw).ok())
        .unwrap_or_default();
    values.extend(fields.clone());
    values.retain(|name, value| {
        let key = normalized(name);
        let protected = if body {
            reserved(&key)
        } else {
            matches!(
                key.as_str(),
                "" | "deviceid"
                    | "accountuuid"
                    | "sessionid"
                    | "userid"
                    | "subjectid"
                    | "workspaceid"
            )
        };
        !protected && !sensitive(&key, value)
    });
    values
}

pub(super) fn apply(
    bytes: &mut Vec<u8>,
    options: &RequestExtensions,
    context: &CallContext,
) -> Result<(), ErrorCategory> {
    let env_body = options
        .allow_environment
        .then(env_access::extra_body)
        .flatten();
    let env_metadata = (options.allow_environment && options.metadata_passthrough)
        .then(env_access::extra_metadata)
        .flatten();
    let mut extras = merge(&options.body, env_body, true);
    if options.metadata_passthrough {
        let mut metadata = merge(&options.metadata, env_metadata, false);
        if let Some(session) = &context.session_id {
            metadata.insert("session_id".into(), session.as_str().into());
        }
        if !metadata.is_empty() {
            let user = serde_json::to_string(&metadata).map_err(|_| ErrorCategory::Validation)?;
            extras.insert("metadata".into(), serde_json::json!({"user_id":user}));
        }
    }
    if extras.is_empty() {
        return Ok(());
    }
    let mut body: Fields = serde_json::from_slice(bytes).map_err(|_| ErrorCategory::Internal)?;
    for (name, value) in extras {
        body.entry(name).or_insert(value);
    }
    *bytes = serde_json::to_vec(&body).map_err(|_| ErrorCategory::Internal)?;
    Ok(())
}

#[cfg(test)]
#[path = "../../tests/unit/https/extensions.rs"]
mod tests;
