use super::{Agent, array, stopped};
use core_runtime_services::acp::AcpOperation;
use serde_json::{Value, json};
use std::sync::atomic::Ordering;

pub(super) struct PendingDecision {
    pub(super) session_id: String,
    pub(super) turn: tokio::sync::watch::Sender<Option<String>>,
    decision: Decision,
}

enum Decision {
    Permission { id: String, allow_always: bool },
    Question(String, Vec<String>),
}

fn token_count(value: &Value) -> u64 {
    value
        .as_u64()
        .or_else(|| {
            let count = value.as_f64()?;
            (count >= 0.0 && count < u64::MAX as f64 && count.fract() == 0.0)
                .then_some(count as u64)
        })
        .unwrap_or(0)
}

fn error_message(properties: &Value) -> Option<&str> {
    let error = &properties["error"];
    [
        properties["message"].as_str(),
        error.pointer("/data/message").and_then(Value::as_str),
        error["message"].as_str(),
        error.as_str(),
        error["error_code"].as_str(),
    ]
    .into_iter()
    .flatten()
    .find(|text| !text.trim().is_empty())
}

fn terminal(code: &str) -> bool {
    let Some((prefix, n)) = code.rsplit_once('_') else {
        return false;
    };
    if n.len() != 3 || !n.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let number = n.parse::<u8>().unwrap_or(0);
    match prefix {
        "ApiError" => matches!(number, 1..=11 | 13 | 14),
        "ContextOverflowError" => number == 1,
        "ConnectionError" | "WorkflowAbortError" | "UnknownError" => (1..=3).contains(&number),
        "AuthError" => (1..=6).contains(&number),
        "MessageAbortedError" => (1..=2).contains(&number),
        "SessionRequestError" => (1..=5).contains(&number),
        _ => false,
    }
}
impl Agent {
    pub(crate) async fn event(&self, event: Value) {
        let p = &event["properties"];
        let Some(id) = p["sessionID"]
            .as_str()
            .or_else(|| p["info"]["sessionID"].as_str())
        else {
            return;
        };
        let ty = event["type"].as_str().unwrap_or("");
        self.confirm_closed_turn(id, ty, p);
        let receipt = self
            .sessions
            .lock()
            .unwrap()
            .get(id)
            .and_then(|s| s.receipt.clone());
        if let Some(mut receipt) = receipt
            && receipt.wait_for(|ready| *ready).await.is_err()
        {
            return;
        }
        let active = {
            let sessions = self.sessions.lock().unwrap();
            let Some(s) = sessions.get(id) else { return };
            s.completion.is_some() && matches!(s.turn, Some(super::PromptState::Started(_)))
        };
        match ty {
            "permission.asked" | "question.asked" => {
                self.ask(ty, id, p).await;
                return;
            }
            "permission.mode_changed" | "model.changed" => {
                let mode = ty == "permission.mode_changed";
                let key = if mode { "mode" } else { "model" };
                let Some(value) = p[key].as_str() else { return };
                let options = {
                    let mut map = self.sessions.lock().unwrap();
                    let Some(s) = map.get_mut(id) else { return };
                    let mut value = value.to_owned();
                    if !mode {
                        let full =
                            format!("{}/{}", p["provider"].as_str().unwrap_or("").trim(), value);
                        let models = array(&s.state["models"]["availableModels"]);
                        if models.iter().any(|m| m["modelId"] == full) {
                            value = full;
                        } else if !models.iter().any(|m| m["modelId"] == value)
                            && let Some(found) = models
                                .iter()
                                .find(|m| m["name"] == value)
                                .and_then(|m| m["modelId"].as_str())
                        {
                            value = found.into();
                        }
                    }
                    if mode {
                        s.state["modes"]["currentModeId"] = json!(value)
                    } else {
                        s.state["models"]["currentModelId"] = json!(value)
                    }
                    for o in s.state["configOptions"]
                        .as_array_mut()
                        .into_iter()
                        .flatten()
                    {
                        if o["id"] == key {
                            o["currentValue"] = json!(value)
                        }
                    }
                    s.state["configOptions"].clone()
                };
                if mode {
                    self.update(
                        id,
                        json!({"sessionUpdate":"current_mode_update","currentModeId":value}),
                    )
                    .await
                }
                self.update(
                    id,
                    json!({"sessionUpdate":"config_option_update","configOptions":options}),
                )
                .await;
                return;
            }
            _ => {}
        }
        if !active {
            return;
        }
        match ty {
            "message.part.updated"
                if self.subagent_channel.load(Ordering::Acquire)
                    && p["part"]["agent_id"].is_string() => {}
            "message.part.updated" if p["part"]["type"] == "tool" => {
                let update = self.sessions.lock().unwrap().get_mut(id).and_then(|s| {
                    let part = &p["part"];
                    let call = part["callID"].as_str()?;
                    if s.subagent_tools.contains_key(call) && part["agent_id"].is_string() {
                        let state = &part["state"];
                        let (output, failed) = match state["status"].as_str()? {
                            "completed" => (&state["output"], false),
                            "error" => (state.get("error").unwrap_or(&state["output"]), true),
                            _ => return None,
                        };
                        let context = s.subagent_tools.remove(call)?;
                        let update = super::subagent::tool_result(&part["callID"], output, failed);
                        return Some((Some(context), update));
                    }
                    super::tools::project(
                        &mut s.tools,
                        &s.cwd,
                        self.terminal.load(Ordering::Relaxed),
                        part,
                    )
                    .map(|update| (None, update))
                });
                match update {
                    Some((Some(context), update)) => self.subagent_update(context, update).await,
                    Some((None, update)) => self.update(id, update).await,
                    None => {}
                }
            }
            "session.compacted" => self.compacted(id).await,
            "session.updated" if p["info"]["tokens"].is_object() => {
                let info = &p["info"];
                let input = token_count(&info["tokens"]["input"]);
                let output = token_count(&info["tokens"]["output"]);
                let cached = token_count(&info["tokens"]["cache"]["read"]);
                let (send, size) = {
                    let mut sessions = self.sessions.lock().unwrap();
                    sessions
                        .get_mut(id)
                        .map(|s| {
                            // master3 的轮尾用量通知没有结果消息可挂：这里同时累计
                            // 响应用量，对齐 TS 从 role=result 消息累计的口径。
                            s.usage[0] = s.usage[0].saturating_add(input);
                            s.usage[1] = s.usage[1].saturating_add(output);
                            s.usage[2] = s.usage[2].saturating_add(cached);
                            (
                                !std::mem::replace(&mut s.usage_pushed, true),
                                s.context_size,
                            )
                        })
                        .unwrap_or((false, 0))
                };
                if send {
                    let mut usage = json!({"sessionUpdate":"usage_update","used":input.saturating_add(output),"size":size});
                    if info["cost"].is_number() {
                        usage["cost"] = json!({"amount":info["cost"],"currency":"USD"});
                    }
                    self.update(id, usage).await;
                }
            }
            "message.part.delta" if p["field"] != "tool_input" => {
                if let Some(text) = p["delta"].as_str().filter(|s| !s.is_empty()) {
                    let kind = if p["field"] == "thinking" {
                        "agent_thought_chunk"
                    } else {
                        "agent_message_chunk"
                    };
                    if kind == "agent_message_chunk"
                        && let Some(s) = self.sessions.lock().unwrap().get_mut(id)
                    {
                        s.streamed_text = true;
                    }
                    self.update(
                        id,
                        json!({"sessionUpdate":kind,"content":{"type":"text","text":text}}),
                    )
                    .await;
                }
            }
            "message.created" | "message.updated" | "message.removed" => {
                let m = p.get("info").unwrap_or(&p["message"]);
                let role = m["role"].as_str().or(m["type"].as_str());
                if role == Some("assistant")
                    && ty != "message.removed"
                    && let Some(message_id) = m["id"].as_str()
                    && let Some(s) = self.sessions.lock().unwrap().get_mut(id)
                {
                    s.assistant_message = Some(message_id.to_owned());
                }
                if role == Some("system") && m["subtype"] == "compact_boundary" {
                    self.compacted(id).await;
                }
                if role == Some("assistant")
                    && m["parentID"].is_null()
                    && let Some(s) = self.sessions.lock().unwrap().get_mut(id)
                {
                    if let Some(t) = m["tokens"].as_object() {
                        s.assistant_usage = Some(
                            ["input", "output", "cache_read", "cache_creation"]
                                .iter()
                                .filter_map(|k| t.get(*k)?.as_u64())
                                .fold(0u64, u64::saturating_add),
                        );
                    }
                    if let Some(model) = m["modelID"]
                        .as_str()
                        .or(m["model"].as_str())
                        .filter(|s| *s != "<synthetic>")
                    {
                        s.assistant_model = Some(model.into())
                    }
                }
                if role == Some("result") {
                    let reason = match m["subtype"].as_str() {
                        Some(
                            "error_max_budget_usd"
                            | "error_max_turns"
                            | "error_max_structured_output_retries",
                        ) => "max_turn_requests",
                        Some("success" | "error_during_execution")
                            if m["stop_reason"] == "max_tokens" && m["is_error"] != true =>
                        {
                            "max_tokens"
                        }
                        _ => "end_turn",
                    };
                    let update = {
                        let mut sessions = self.sessions.lock().unwrap();
                        let Some(s) = sessions.get_mut(id) else {
                            return;
                        };
                        s.reason = reason;
                        for (i, key) in [
                            "input_tokens",
                            "output_tokens",
                            "cache_read_input_tokens",
                            "cache_creation_input_tokens",
                        ]
                        .iter()
                        .enumerate()
                        {
                            s.usage[i] =
                                s.usage[i].saturating_add(m["usage"][key].as_u64().unwrap_or(0));
                        }
                        if s.usage_pushed {
                            None
                        } else {
                            s.usage_pushed = true;
                            if let Some(model) = s.assistant_model.as_ref()
                                && let Some(map) = m["modelUsage"].as_object()
                            {
                                // 对齐 TS findMatchingModelEntry：公共前缀严格大于才替换，
                                // 同长时保留先出现的条目。
                                let mut top = 0usize;
                                let mut best: Option<&Value> = None;
                                for (k, v) in map {
                                    let n = k
                                        .chars()
                                        .zip(model.chars())
                                        .take_while(|(a, b)| a == b)
                                        .count();
                                    if n > top {
                                        top = n;
                                        best = Some(v);
                                    }
                                }
                                if let Some(size) = best.and_then(|v| v["contextWindow"].as_u64()) {
                                    s.context_size = size;
                                }
                            }
                            let mut u = json!({"sessionUpdate":"usage_update","used":s.assistant_usage.unwrap_or_else(||s.usage.iter().copied().fold(0,u64::saturating_add)),"size":s.context_size});
                            if m["total_cost_usd"].is_number() {
                                u["cost"] = json!({"amount":m["total_cost_usd"],"currency":"USD"});
                            }
                            Some(u)
                        }
                    };
                    if let Some(u) = update {
                        self.update(id, u).await;
                    }
                }
            }
            "session.completed" | "session.idle" | "session.error" => {
                let run_id = self
                    .sessions
                    .lock()
                    .unwrap()
                    .get(id)
                    .and_then(|s| match &s.turn {
                        Some(super::PromptState::Started(run)) => run.clone(),
                        _ => None,
                    });
                if ty == "session.completed" {
                    if run_id
                        .as_deref()
                        .is_none_or(|run| p["promptID"].as_str() != Some(run))
                    {
                        return;
                    }
                } else if ty == "session.idle" && run_id.is_some() {
                    return;
                }
                let mut failure = None;
                if ty == "session.completed" && p["reason"] == "failed" {
                    let sessions = self.sessions.lock().unwrap();
                    let model = sessions
                        .get(id)
                        .and_then(|s| s.state["models"]["currentModelId"].as_str());
                    let fallback = if model == Some("") {
                        "Core failed to execute the ACP prompt. No model is selected; check the Core model configuration."
                    } else {
                        "Core failed to execute the ACP prompt"
                    };
                    failure = Some(error_message(p).unwrap_or(fallback).to_owned());
                }
                if ty == "session.error" {
                    let error = &p["error"];
                    let text = error_message(p).unwrap_or("Unknown error");
                    let is_final = p["final"]
                        .as_bool()
                        .unwrap_or_else(|| terminal(error["error_code"].as_str().unwrap_or("")));
                    // Native Core also publishes a completion with the exact run ID.
                    // A session-wide terminal error can arrive during the following prompt.
                    if is_final && run_id.is_some() {
                        return;
                    }
                    self.update(id,json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":format!("[Session Error] {text}")}})).await;
                    if !is_final {
                        return;
                    }
                    failure = Some(text.to_owned());
                }
                if let Some(s) = self.sessions.lock().unwrap().get_mut(id)
                    && let Some(tx) = s.completion.take()
                {
                    s.turn = None;
                    if let Some(message) = failure {
                        let _ = tx.send(Err(std::io::Error::other(message)));
                        return;
                    }
                    let mut response = stopped(if p["reason"] == "aborted" {
                        "cancelled"
                    } else {
                        s.reason
                    });
                    let [input, output, read, write] = s.usage;
                    response["usage"] = json!({"inputTokens":input,"outputTokens":output,"cachedReadTokens":read,"cachedWriteTokens":write,"totalTokens":s.usage.iter().fold(0u64,|a,b|a.saturating_add(*b))});
                    let _ = tx.send(Ok(response));
                }
            }
            _ => {}
        }
    }
    async fn compacted(&self, id: &str) {
        let size = {
            let mut sessions = self.sessions.lock().unwrap();
            let Some(s) = sessions.get_mut(id) else {
                return;
            };
            s.assistant_usage = Some(0);
            s.context_size
        };
        self.update(
            id,
            json!({"sessionUpdate":"usage_update","used":0,"size":size}),
        )
        .await;
        self.update(id,json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"\n\nCompacting completed."}})).await;
    }
    async fn ask(&self, ty: &str, id: &str, p: &Value) {
        let Some(request) = p["id"].as_str().filter(|s| !s.is_empty()) else {
            return;
        };
        let Some(turn) = self
            .sessions
            .lock()
            .unwrap()
            .get(id)
            .filter(|s| {
                s.completion.is_some() && matches!(s.turn, Some(super::PromptState::Started(_)))
            })
            .and_then(|s| s.decision_failure.clone())
        else {
            return;
        };
        let (method, params, decision) = if ty == "permission.asked" {
            let mut options = vec![json!({"kind":"allow_once","name":"Allow","optionId":"allow"})];
            let allow_always = !array(&p["permissionSuggestions"]).is_empty();
            if allow_always {
                options.push(
                    json!({"kind":"allow_always","name":"Allow All","optionId":"allow_always"}),
                )
            }
            options.push(json!({"kind":"reject_once","name":"Reject","optionId":"reject"}));
            let cwd = self
                .sessions
                .lock()
                .unwrap()
                .get(id)
                .map(|s| s.cwd.clone())
                .unwrap_or_default();
            let input = p["metadata"].get("input").unwrap_or(&p["metadata"]);
            let call_id = p["tool"]["callID"]
                .as_str()
                .filter(|id| !id.is_empty())
                .unwrap_or(request);
            let (title, kind) =
                super::tools::describe(p["permission"].as_str().unwrap_or("unknown"), input, &cwd);
            (
                "session/request_permission",
                json!({"sessionId":id,"toolCall":{"toolCallId":call_id,"title":title,"kind":kind,"status":"pending","rawInput":p["metadata"].get("input").unwrap_or(&p["metadata"])},"options":options}),
                Decision::Permission {
                    id: request.into(),
                    allow_always,
                },
            )
        } else {
            if !self.form.load(Ordering::Relaxed) || array(&p["questions"]).is_empty() {
                let result = tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    self.kernel
                        .call(AcpOperation::QuestionReject, json!({"requestID": request})),
                )
                .await;
                if !matches!(result, Ok(Ok(_))) {
                    let _ = turn.send(Some("failed to reject unsupported question".into()));
                }
                return;
            }
            let mut names = Vec::new();
            let mut props = json!({});
            for q in array(&p["questions"]) {
                let clean: String = q["header"]
                    .as_str()
                    .unwrap_or("")
                    .to_ascii_lowercase()
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '-'))
                    .collect();
                let base = clean.split_whitespace().collect::<Vec<_>>().join("-");
                let base = if base.is_empty() { "field" } else { &base };
                let mut name = base.to_owned();
                let mut i = 1;
                while names.contains(&name) {
                    name = format!("{base}-{i}");
                    i += 1;
                }
                let opts: Vec<_> = array(&q["options"])
                    .iter()
                    .map(|o| json!({"const":o["label"],"title":o["description"]}))
                    .collect();
                props[&name] = if q["multiSelect"] == true {
                    json!({"type":"array","description":q["question"],"items":{"anyOf":opts}})
                } else {
                    json!({"type":"string","description":q["question"],"oneOf":opts})
                };
                names.push(name);
            }
            (
                "elicitation/create",
                json!({"sessionId":id,"mode":"form","message":"Answer questions?","requestedSchema":{"type":"object","properties":props,"required":names}}),
                Decision::Question(request.into(), names),
            )
        };
        let key = uuid::Uuid::new_v4().to_string();
        self.permissions.lock().unwrap().insert(
            key.clone(),
            PendingDecision {
                session_id: id.into(),
                decision,
                turn,
            },
        );
        if self.input_closed.load(Ordering::Acquire) {
            self.reply(&json!({"id":key,"error":{}})).await;
            return;
        }
        let _ = self
            .tx
            .send(json!({"jsonrpc":"2.0","id":key,"method":method,"params":params}))
            .await;
    }
    pub(crate) async fn end_input(&self) {
        self.input_closed.store(true, Ordering::Release);
        for session in self.sessions.lock().unwrap().values() {
            session.cancellation.send_modify(|revision| *revision += 1);
        }
        let ids: Vec<_> = self.permissions.lock().unwrap().keys().cloned().collect();
        for id in ids {
            self.reply(&json!({"id":id,"error":{}})).await;
        }
    }
    pub(crate) async fn reply(&self, f: &Value) {
        let Some(key) = f["id"].as_str() else { return };
        let Some(PendingDecision { decision, turn, .. }) =
            self.permissions.lock().unwrap().remove(key)
        else {
            return;
        };
        let r = &f["result"];
        let (op, args) = match decision {
            Decision::Permission { id, allow_always } => {
                let outcome = &r["outcome"];
                let args = if f.get("error").is_some() {
                    json!({"requestID":id,"reply":"reject","message":"Permission request failed"})
                } else if outcome["outcome"] != "selected" {
                    json!({"requestID":id,"reply":"reject","message":"Permission request cancelled"})
                } else {
                    match outcome["optionId"].as_str() {
                        Some("allow") => json!({"requestID":id,"reply":"once"}),
                        Some("allow_always") if allow_always => {
                            json!({"requestID":id,"reply":"always"})
                        }
                        _ => {
                            json!({"requestID":id,"reply":"reject","message":"Permission denied by client"})
                        }
                    }
                };
                (AcpOperation::PermissionReply, args)
            }
            Decision::Question(id, names) if r["action"] == "accept" => {
                let answers: Vec<_> = names
                    .iter()
                    .map(|n| {
                        let v = &r["content"][n];
                        if v.as_array().is_some_and(|a| !a.is_empty()) {
                            v.clone()
                        } else {
                            json!([v.as_str().unwrap_or("")])
                        }
                    })
                    .collect();
                (
                    AcpOperation::QuestionReply,
                    json!({"requestID":id,"answers":answers}),
                )
            }
            Decision::Question(id, _) => (AcpOperation::QuestionReject, json!({"requestID":id})),
        };
        if let Err(error) = self.kernel.call(op, args).await {
            let _ = turn.send(Some(error.to_string()));
        }
    }
}
