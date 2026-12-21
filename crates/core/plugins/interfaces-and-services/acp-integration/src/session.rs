//! Translate kernel session metadata and ACP request content.
use core_runtime_services::acp::AcpKernel;
use core_runtime_services::acp::AcpOperation;
use serde_json::{Value, json};
use std::{io, time::Duration};

pub(crate) fn required<'a>(v: &'a Value, k: &str) -> io::Result<&'a str> {
    v.get(k)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, format!("missing {k}")))
}

pub(crate) fn array(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}

pub(crate) async fn optional(k: &dyn AcpKernel, op: AcpOperation, params: Value) -> Value {
    tokio::time::timeout(Duration::from_secs(5), k.call(op, params))
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or(Value::Null)
}

pub(crate) fn session_id(v: &Value) -> Option<&str> {
    ["sessionID", "sessionId", "id"]
        .into_iter()
        .find_map(|k| v[k].as_str())
        .filter(|s| !s.is_empty())
}

pub(crate) async fn snapshot(k: &dyn AcpKernel, cwd: &str, mode: &str, id: &str) -> Value {
    let (providers, _, selection) = tokio::join!(
        optional(k, AcpOperation::ConfigProviders, json!({"directory":cwd})),
        optional(k, AcpOperation::AppAgents, json!({"directory":cwd})),
        optional(k, AcpOperation::SessionGetModel, json!({"sessionID":id}))
    );
    let modes = [
        (
            "default",
            "Default",
            "Standard behavior, prompts for dangerous operations",
        ),
        (
            "acceptEdits",
            "Accept Edits",
            "Auto-accept file edit operations",
        ),
        (
            "plan",
            "Plan Mode",
            "Planning mode, no actual tool execution",
        ),
        (
            "auto",
            "Auto",
            "Use a model classifier to approve/deny permission prompts.",
        ),
        (
            "dontAsk",
            "Don't Ask",
            "Deny operations that require confirmation",
        ),
        (
            "bypassPermissions",
            "Bypass Permissions",
            "Skip all permission checks",
        ),
    ];
    let mut models = Vec::new();
    let mut model_options = Vec::new();
    for provider in array(&providers.get("data").unwrap_or(&providers)["providers"]) {
        let Some(entries) = provider["models"].as_object() else {
            continue;
        };
        let id = provider["id"].as_str().unwrap_or("").trim();
        for (key, value) in entries {
            let mid = if id.is_empty() {
                key.clone()
            } else {
                format!("{id}/{key}")
            };
            let name = value["display_name"]
                .as_str()
                .or_else(|| value["name"].as_str())
                .unwrap_or(&mid);
            let mut model = json!({"modelId":mid,"name":name});
            let mut opt = json!({"value":mid,"name":name});
            if let Some(desc) = value["description"].as_str() {
                model["description"] = json!(desc);
                opt["description"] = json!(desc);
            }
            models.push(model);
            model_options.push(opt);
        }
    }
    let model = &selection["model_selection"];
    let current = match (model["provider_id"].as_str(), model["model_id"].as_str()) {
        (Some(provider), Some(id)) if !provider.is_empty() && !id.is_empty() => {
            format!("{provider}/{id}")
        }
        _ => String::new(),
    };
    json!({"modes":{"currentModeId":mode,"availableModes":modes.map(|(id,name,desc)|json!({"id":id,"name":name,"description":desc}))},
        "models":{"currentModelId":current,"availableModels":models},
        "configOptions":[{"id":"mode","category":"mode","name":"Mode","description":"Session permission mode","type":"select","currentValue":mode,
        "options":modes.map(|(value,name,desc)|json!({"value":value,"name":name,"description":desc}))},
        {"id":"model","category":"model","name":"Model","description":"AI model to use","type":"select","currentValue":current,"options":model_options}]})
}

pub(crate) async fn available_commands(k: &dyn AcpKernel, cwd: &str) -> Value {
    let (commands, skills) = tokio::join!(
        optional(
            k,
            AcpOperation::CommandList,
            json!({"directory":cwd,"listAll":true})
        ),
        optional(
            k,
            AcpOperation::SkillList,
            json!({"directory":cwd,"includeBundled":true})
        ),
    );
    let commands = array(commands.get("data").unwrap_or(&commands));
    let mut projected = Vec::new();
    for cmd in commands {
        if cmd["isHidden"] == true
            || cmd["userInvocable"] == false
            || cmd.get("type").is_some_and(|t| t != "prompt")
        {
            continue;
        }
        let mut out = json!({"name":cmd["name"]});
        if let Some(desc) = cmd.get("description") {
            out["description"] = desc.clone();
        }
        if let Some(h) = cmd["argumentHint"].as_str() {
            out["input"] = json!({"hint":h});
        }
        projected.push(out);
    }
    for skill in array(skills.get("data").unwrap_or(&skills)) {
        if skill["enabled"] != false
            && skill["userInvocable"] != false
            && skill["name"].is_string()
            && !commands.iter().any(|c| c["name"] == skill["name"])
        {
            projected.push(json!({"name":skill["name"],"description":skill["description"].as_str().unwrap_or("")}));
        }
    }
    for (name, desc) in [
        ("init", "Initialize project AGENTS.md file"),
        ("review", "Run local code review"),
        ("commit", "Commit management"),
        (
            "insights",
            "Generate a report analyzing your CodeAgent sessions",
        ),
    ] {
        projected.push(json!({"name":name,"description":desc}));
    }
    json!(projected)
}

pub(crate) fn mcp(servers: &Value, supports_sse: bool) -> Value {
    let mut configs = json!({});
    for server in array(servers) {
        let Some(name) = server["name"].as_str() else {
            continue;
        };
        let remote = server["type"] == "http" || (supports_sse && server["type"] == "sse");
        let mut config = match server["type"].as_str() {
            Some(kind) if remote && server["url"].is_string() => {
                json!({"type":kind,"url":server["url"]})
            }
            None | Some("stdio") if server["command"].is_string() => {
                json!({"type":"stdio","command":server["command"]})
            }
            _ => continue,
        };
        if !remote && !array(&server["args"]).is_empty() {
            config["args"] = server["args"].clone();
        }
        let key = if remote { "headers" } else { "env" };
        for entry in array(&server[key]) {
            if let Some(k) = entry["name"].as_str() {
                config[key][k] = entry["value"].clone();
            }
        }
        config["scope"] = json!("dynamic");
        configs[name] = config;
    }
    configs
}

pub(crate) fn prompt_parts(prompt: &Value) -> io::Result<Vec<Value>> {
    let mut parts = Vec::new();
    let mut text = Vec::new();
    let mut image = false;
    for b in array(prompt) {
        let value = match b["type"].as_str() {
            Some("text") => b["text"].as_str().unwrap_or("").to_owned(),
            Some("resource") => {
                let resource = &b["resource"];
                if let Some(text) = resource["text"].as_str() {
                    text.to_owned()
                } else {
                    let data = required(resource, "blob")?;
                    let mime = required(resource, "mimeType")?;
                    if !mime
                        .strip_prefix("image/")
                        .is_some_and(|subtype| !subtype.is_empty())
                    {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "unsupported embedded resource MIME type",
                        ));
                    }
                    parts.push(image_part(mime, data));
                    image = true;
                    continue;
                }
            }
            Some("resource_link") => {
                let details = ["name", "uri"]
                    .into_iter()
                    .filter_map(|k| {
                        b[k].as_str()
                            .filter(|s| !s.is_empty())
                            .map(|s| format!("{k}={s}"))
                    })
                    .collect::<Vec<_>>();
                if details.is_empty() {
                    "Resource link".into()
                } else {
                    format!("Resource link: {}", details.join(", "))
                }
            }
            Some("image") => {
                if let Some(data) = b["data"].as_str().filter(|s| !s.is_empty()) {
                    image = true;
                    let mime = b["mimeType"].as_str().unwrap_or("image/png");
                    parts.push(image_part(mime, data));
                }
                continue;
            }
            _ => continue,
        };
        parts.push(json!({"type":"text","text":value}));
        if !value.is_empty() {
            text.push(value);
        }
    }
    let joined = text.join("\n");
    Ok(if joined.trim().is_empty() {
        vec![]
    } else if image {
        parts
    } else {
        vec![json!({"type":"text","text":joined})]
    })
}

fn image_part(mime: &str, data: &str) -> Value {
    json!({"type":"file","url":format!("data:{mime};base64,{data}"),"mime":mime,"filename":"image"})
}
