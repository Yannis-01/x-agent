//! Adapt the optional subagent message queue to the IDE extension channel.
use super::{Agent, array, tools};
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};
/// Native task events identify the child session by task_id. Track only messages
/// from its assistant; the first text part in a child session is its user prompt.
pub(super) struct ChildTask {
    context: Value,
    assistant: Option<String>,
    parts: HashMap<String, PartProgress>,
    tools: HashMap<String, (String, Value)>,
}

#[derive(Default)]
struct PartProgress {
    delivered: usize,
    delta_bytes: usize,
}

impl ChildTask {
    fn update(&mut self, kind: &str, p: &Value, cwd: &str) -> Option<Value> {
        if matches!(kind, "message.created" | "message.updated") {
            let info = &p["info"];
            if info["role"] == "assistant"
                && let Some(id) = info["id"].as_str()
                && self.assistant.as_deref() != Some(id)
            {
                self.assistant = Some(id.to_owned());
                self.parts.clear();
            }
            return None;
        }
        let (field, id, message, text) = match kind {
            "message.part.delta" => (
                p["field"].as_str()?,
                p["partID"].as_str()?,
                p["messageID"].as_str()?,
                p["delta"].as_str()?,
            ),
            "message.part.updated" => {
                let part = &p["part"];
                if part["type"] == "tool" {
                    return tools::project(&mut self.tools, cwd, false, part);
                }
                (
                    part["type"].as_str()?,
                    part["id"].as_str()?,
                    part["messageID"].as_str()?,
                    part["text"].as_str()?,
                )
            }
            _ => return None,
        };
        if self.assistant.as_deref()? != message {
            return None;
        }
        let update = match field {
            "text" => "agent_message_chunk",
            "thinking" | "reasoning" => "agent_thought_chunk",
            _ => return None,
        };
        let progress = self.parts.entry(id.to_owned()).or_default();
        // Deltas advance independently of snapshots. Emit their union once.
        let offset = if kind == "message.part.delta" {
            let offset = progress.delta_bytes;
            progress.delta_bytes += text.len();
            offset
        } else {
            0
        };
        let suffix = text.get(progress.delivered.saturating_sub(offset)..)?;
        if suffix.is_empty() {
            return None;
        }
        progress.delivered = offset + text.len();
        Some(json!({"sessionUpdate":update,"content":{"type":"text","text":suffix}}))
    }
}

impl Agent {
    /// Returns true for child message frames consumed by the independent channel.
    pub(crate) async fn project_child_event(&self, event: &Value) -> bool {
        let p = &event["properties"];
        let (Some(kind), Some(id)) = (event["type"].as_str(), p["sessionID"].as_str()) else {
            return false;
        };
        let projected = {
            let mut sessions = self.sessions.lock().unwrap();
            if matches!(kind, "task.started" | "task.notification") {
                let Some(task) = p["task_id"]
                    .as_str()
                    .filter(|task| !task.is_empty() && *task != id)
                else {
                    return false;
                };
                let Some((root, owner)) = sessions
                    .iter_mut()
                    .find(|(root, s)| root.as_str() == id || s.children.contains_key(id))
                else {
                    return false;
                };
                if kind == "task.notification" {
                    owner.children.remove(task);
                } else if p["task_type"] == "local_agent" {
                    owner.children.entry(task.to_owned()).or_insert_with(|| ChildTask {
                        context: json!({"sessionId":root,"taskId":task,"toolCallId":p["tool_use_id"],"agentType":p["agent_type"]}),
                        assistant: None, parts: HashMap::new(), tools: HashMap::new(),
                    });
                }
                return false;
            }
            if !matches!(
                kind,
                "message.created"
                    | "message.updated"
                    | "message.part.updated"
                    | "message.part.delta"
            ) {
                return false;
            }
            // Some hosts tag a child part on the parent's stream. Prefer the
            // task association so those frames do not also reach session/update.
            let child = [
                p["part"]["agent_id"].as_str(),
                p["agent_id"].as_str(),
                p["task_id"].as_str(),
            ]
            .into_iter()
            .flatten()
            .find(|tag| {
                sessions
                    .get(id)
                    .is_some_and(|owner| owner.children.contains_key(*tag))
            })
            .unwrap_or(id);
            let Some(owner) = sessions
                .values_mut()
                .find(|owner| owner.children.contains_key(child))
            else {
                return false;
            };
            let task = owner.children.get_mut(child).unwrap();
            task.update(kind, p, &owner.cwd)
                .map(|update| (task.context.clone(), update))
        };
        if let Some((context, update)) = projected {
            self.subagent_update(context, update).await;
        }
        true
    }
    pub(crate) async fn forward_subagents(
        &self,
        mut stream: core_runtime_services::acp::AcpEventStream<'_>,
    ) {
        while let Some(Ok(message)) = stream.next().await {
            self.subagent(message).await;
        }
        self.subagent_channel
            .store(false, std::sync::atomic::Ordering::Release);
    }

    pub(crate) async fn subagent(&self, event: Value) {
        let Some(id) = event["_cac_sessionId"].as_str() else {
            return;
        };
        if !self.sessions.lock().unwrap().contains_key(id) {
            return;
        }
        let context = json!({"sessionId":id,"taskId":event["task_id"],"toolCallId":event["tool_use_id"],"agentType":event["agent_type"]});
        for block in array(&event["message"]["message"]["content"]) {
            let update = match block["type"].as_str() {
                Some("text") => {
                    json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":block["text"].as_str().unwrap_or("")}})
                }
                Some("thinking") => {
                    json!({"sessionUpdate":"agent_thought_chunk","content":{"type":"text","text":block["thinking"].as_str().unwrap_or("")}})
                }
                Some("tool_use") => {
                    if let Some(call) = block["id"].as_str()
                        && let Some(session) = self.sessions.lock().unwrap().get_mut(id)
                    {
                        session.subagent_tools.insert(call.into(), context.clone());
                    }
                    let name = block["name"].as_str().unwrap_or("unknown");
                    let (title, kind) = tools::describe(name, &block["input"], "");
                    json!({"sessionUpdate":"tool_call","toolCallId":block["id"],"title":title,"kind":kind,"rawInput":block["input"],"status":"pending","_meta":{"codeAgentCLI":{"toolName":name}}})
                }
                Some("tool_result") => {
                    if let Some(call) = block["tool_use_id"].as_str()
                        && let Some(session) = self.sessions.lock().unwrap().get_mut(id)
                    {
                        session.subagent_tools.remove(call);
                    }
                    tool_result(
                        &block["tool_use_id"],
                        &block["content"],
                        block["is_error"] == true,
                    )
                }
                _ => continue,
            };
            self.subagent_update(context.clone(), update).await;
        }
    }

    pub(super) async fn subagent_update(&self, mut context: Value, update: Value) {
        context["timestamp"] = json!(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64
        );
        context["update"] = update;
        let _ = self
            .tx
            .send(json!({"jsonrpc":"2.0","method":"_subagent/update","params":context}))
            .await;
    }
}

pub(super) fn tool_result(call: &Value, output: &Value, failed: bool) -> Value {
    let mut update = json!({"sessionUpdate":"tool_call_update","toolCallId":call,"status":if failed {"failed"} else {"completed"}});
    let content = super::content::result("unknown", output, failed);
    if !content.is_empty() {
        update["content"] = json!(content);
    }
    update
}

#[cfg(test)]
#[path = "../../tests/unit/agent/subagent.rs"]
mod tests;
