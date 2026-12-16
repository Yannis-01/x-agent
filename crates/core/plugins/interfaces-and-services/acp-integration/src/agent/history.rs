//! Replay one ACP message identity across all parts of a stored Core message.
use super::{Agent, array, tools};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::atomic::Ordering;
const SYNTHETIC: &[&str] = &[
    "[Request interrupted by user]",
    "[Request interrupted by user for tool use]",
    "No response requested.",
    "The user doesn't want to take this action right now. STOP what you are doing and wait for the user to tell you how to proceed.",
    "The user doesn't want to proceed with this tool use. The tool use was rejected (eg. if it was a file edit, the new_string was NOT written to the file). STOP what you are doing and wait for the user to tell you how to proceed.",
];
impl Agent {
    pub(super) async fn last_assistant(&self, id: &str, cwd: &str, message_id: &str) {
        let history = crate::session::optional(
            self.kernel.as_ref(),
            core_runtime_services::acp::AcpOperation::SessionMessages,
            json!({"sessionID":id,"directory":cwd}),
        )
        .await;
        let messages = array(
            history
                .get("messages")
                .or_else(|| history.get("data"))
                .unwrap_or(&history),
        );
        if let Some(message) = messages
            .iter()
            .rev()
            .find(|m| m["info"]["role"] == "assistant" && m["info"]["id"] == message_id)
        {
            for p in array(&message["parts"]) {
                if p["type"] == "text"
                    && let Some(text) = p["text"].as_str().filter(|s| !s.is_empty())
                {
                    self.update(id,json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":text}})).await;
                }
            }
        }
    }
    pub(super) async fn replay(&self, id: &str, cwd: &str, history: &Value) {
        let context_size = self
            .sessions
            .lock()
            .unwrap()
            .get(id)
            .map(|s| s.context_size);
        let mut last_usage = None;
        for m in array(
            history
                .get("messages")
                .or_else(|| history.get("data"))
                .unwrap_or(history),
        ) {
            let info = &m["info"];
            let Some(role @ ("assistant" | "user")) = info["role"].as_str() else {
                continue;
            };
            if role == "assistant" {
                if let Some(mut usage) =
                    context_size.and_then(|size| replay_usage(&info["tokens"], size))
                {
                    if info["cost"].is_number() {
                        usage["cost"] = json!({"amount":info["cost"],"currency":"USD"});
                    }
                    last_usage = Some(usage);
                }
            }
            let parts = array(&m["parts"]);
            if parts.first().is_some_and(|p| {
                p["type"] == "text" && p["text"].as_str().is_some_and(|s| SYNTHETIC.contains(&s))
            }) {
                continue;
            }
            let message_id = uuid::Uuid::new_v4().to_string();
            let terminal = self.terminal.load(Ordering::Relaxed);
            for p in parts {
                let mut update = match p["type"].as_str() {
                    Some(ty @ ("text" | "reasoning")) => {
                        let Some(text) = p["text"].as_str().filter(|s| !s.trim().is_empty()) else {
                            continue;
                        };
                        let kind = if ty == "reasoning" {
                            "agent_thought_chunk"
                        } else if role == "user" {
                            "user_message_chunk"
                        } else {
                            "agent_message_chunk"
                        };
                        json!({"sessionUpdate":kind,"content":{"type":"text","text":text}})
                    }
                    Some("file") => {
                        let Some(content) = replay_image(p) else {
                            continue;
                        };
                        let kind = if role == "user" {
                            "user_message_chunk"
                        } else {
                            "agent_message_chunk"
                        };
                        json!({"sessionUpdate":kind,"content":content})
                    }
                    Some("tool") => {
                        // A stored pending part has no result. Only the owning turn can
                        // still deliver an approval or a tool result on this connection.
                        let live = self.sessions.lock().unwrap().get(id).is_some_and(|s| {
                            matches!(s.turn, Some(super::PromptState::Started(_)))
                                && s.assistant_message
                                    .as_deref()
                                    .is_none_or(|message| info["id"].as_str() == Some(message))
                        });
                        let Some(u) = replay_tool(p, cwd, terminal, live) else {
                            continue;
                        };
                        u
                    }
                    _ => continue,
                };
                if update["sessionUpdate"] != "plan" {
                    update["messageId"] = json!(message_id);
                }
                self.update(id, update).await;
            }
        }
        if let Some(u) = last_usage {
            self.update(id, u).await;
        }
    }
}
fn replay_image(part: &Value) -> Option<Value> {
    let (mime, data) = part["url"]
        .as_str()?
        .strip_prefix("data:")?
        .split_once(";base64,")?;
    if !mime.starts_with("image/") || data.is_empty() {
        return None;
    }
    Some(json!({"type":"image","mimeType":mime,"data":data}))
}

fn replay_usage(tokens: &Value, size: u64) -> Option<Value> {
    let used = [
        ("input", "input_tokens"),
        ("output", "output_tokens"),
        ("cacheRead", "cache_read_input_tokens"),
        ("cacheWrite", "cache_creation_input_tokens"),
    ]
    .into_iter()
    .filter_map(|(key, legacy)| tokens[key].as_u64().or_else(|| tokens[legacy].as_u64()))
    .reduce(u64::saturating_add)?;
    Some(json!({"sessionUpdate":"usage_update","used":used,"size":size}))
}

fn replay_tool(part: &Value, cwd: &str, terminal: bool, live: bool) -> Option<Value> {
    let mut cache = HashMap::new();
    let mut p = part.clone();
    let state = p["state"].as_object()?.clone();
    p["state"]["status"] = json!("running");
    let mut update = tools::project(&mut cache, cwd, terminal, &p)?;
    if update["sessionUpdate"] == "plan" {
        return Some(update);
    }
    update.as_object_mut()?.remove("kind");
    match state.get("status")?.as_str()? {
        "pending" => {
            if !live {
                update["status"] = json!("failed");
                update["content"] = json!([{"type":"content","content":{
                    "type":"text","text":"This turn ended without a recorded tool result. The tool call cannot be resumed."
                }}]);
            }
            return Some(update);
        }
        status @ ("running" | "stalled") => {
            update["status"] = json!("in_progress");
            if status == "stalled" {
                update["_meta"]["codeAgentCLI"]["stalled"] = json!(true);
            }
            return Some(update);
        }
        "completed" | "error" => p["state"] = Value::Object(state),
        _ => return None,
    }
    let mut complete = tools::project(&mut cache, cwd, terminal, &p)?;
    complete["rawInput"] = update["rawInput"].clone();
    complete["sessionUpdate"] = json!("tool_call");
    Some(complete)
}

#[cfg(test)]
#[path = "../../tests/unit/agent/history.rs"]
mod tests;
