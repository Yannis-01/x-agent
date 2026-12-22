//! Connection-scoped ACP session registry and request dispatch.
use crate::session::{array, mcp, optional, prompt_parts, required, session_id, snapshot};
use core_runtime_services::acp::AcpKernel;
use core_runtime_services::acp::AcpOperation;
use futures_util::future::join_all;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{Mutex as AsyncMutex, mpsc, oneshot, watch};

mod closing;
mod commands;
mod content;
mod events;
mod history;
mod subagent;
mod tools;
use events::PendingDecision;
enum PromptState {
    Submitting,
    Started(Option<String>),
}

pub(crate) struct CommandRefresh {
    id: String,
    cwd: String,
    commands: Arc<tokio::sync::OnceCell<Value>>,
}

struct Session {
    _lease: Option<Box<dyn Send + Sync>>,
    cwd: String,
    state: Value,
    commands: Arc<tokio::sync::OnceCell<Value>>,
    gate: Arc<AsyncMutex<()>>,
    /// Held until Core acknowledges cancellation; true while its outcome is unknown.
    abort_gate: Arc<AsyncMutex<bool>>,
    cancellation: watch::Sender<u64>,
    /// Set while Core may still be executing a prompt submitted by this connection.
    turn: Option<PromptState>,
    receipt: Option<watch::Receiver<bool>>,
    completion: Option<oneshot::Sender<io::Result<Value>>>,
    decision_failure: Option<watch::Sender<Option<String>>>,
    reason: &'static str,
    tools: HashMap<String, (String, Value)>,
    children: HashMap<String, subagent::ChildTask>,
    subagent_tools: HashMap<String, Value>,
    usage: [u64; 4],
    usage_pushed: bool,
    streamed_text: bool,
    assistant_message: Option<String>,
    context_size: u64,
    assistant_usage: Option<u64>,
    assistant_model: Option<String>,
}
pub(crate) struct Agent {
    kernel: Arc<dyn AcpKernel>,
    pub(crate) subagent_channel: std::sync::atomic::AtomicBool,
    form: std::sync::atomic::AtomicBool,
    terminal: std::sync::atomic::AtomicBool,
    version: String,
    tx: mpsc::Sender<Value>,
    event_failure: Mutex<watch::Sender<Option<String>>>,
    closing: Arc<Mutex<HashMap<String, closing::PendingClose>>>,
    sessions: Mutex<HashMap<String, Session>>,
    input_closed: std::sync::atomic::AtomicBool,
    permissions: Mutex<HashMap<String, PendingDecision>>,
}
fn missing() -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, "Session not found")
}
fn stopped(reason: &str) -> Value {
    json!({"stopReason":reason,"_meta":{}})
}
fn session_timestamp(value: &Value) -> Option<time::OffsetDateTime> {
    let millis = value.as_f64()?;
    if millis.fract() != 0.0 {
        return None;
    }
    time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(millis as i64) * 1_000_000).ok()
}
impl Agent {
    pub(crate) fn new(
        kernel: Arc<dyn AcpKernel>,
        subagent_channel: bool,
        version: &str,
        tx: mpsc::Sender<Value>,
    ) -> Self {
        Self {
            kernel,
            subagent_channel: subagent_channel.into(),
            form: Default::default(),
            terminal: Default::default(),
            version: if version.is_empty() { "0.0.0" } else { version }.into(),
            tx,
            event_failure: Mutex::new(watch::channel(None).0),
            closing: Default::default(),
            sessions: Mutex::default(),
            input_closed: Default::default(),
            permissions: Mutex::default(),
        }
    }
    pub(crate) fn events_disconnected(&self, error: io::Error) {
        self.event_failure
            .lock()
            .unwrap()
            .send_replace(Some(error.to_string()));
        for session in self.sessions.lock().unwrap().values_mut() {
            session.completion = None;
            session.receipt = None;
        }
        self.permissions.lock().unwrap().clear();
    }

    pub(crate) fn events_reconnected(&self) {
        // Existing turns retain the failed stream's receiver until their abort completes.
        *self.event_failure.lock().unwrap() = watch::channel(None).0;
    }

    async fn update(&self, id: &str, update: Value) {
        let _=self.tx.send(json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":id,"update":update}})).await;
    }
    pub(crate) async fn request(&self, method: &str, p: &Value) -> io::Result<Value> {
        match method {
            "initialize" => {
                self.form.store(
                    p.pointer("/clientCapabilities/elicitation/form")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    std::sync::atomic::Ordering::Relaxed,
                );
                self.terminal.store(
                    p.pointer("/clientCapabilities/_meta/terminal_output")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    std::sync::atomic::Ordering::Relaxed,
                );
                Ok(
                    json!({"protocolVersion":1,"agentInfo":{"name":"codeagentcli","title":"CodeAgentCLI","version":self.version},"agentCapabilities":{"_meta":{"codeAgentCLI":{"promptQueueing":true}},"promptCapabilities":{"image":self.kernel.supports_image_prompts(),"embeddedContext":true},"loadSession":true,"sessionCapabilities":{"additionalDirectories":{},"fork":{},"list":{},"resume":{},"close":{}},"mcpCapabilities":{"http":true,"sse":self.kernel.supports_mcp_sse()}}}),
                )
            }
            "authenticate" => Ok(json!({})),
            "session/list" => self.list(p).await,
            "session/prompt" => self.prompt(p).await,
            "session/close" => self.close_session(required(p, "sessionId")?).await,
            "session/cancel" => {
                let id = required(p, "sessionId")?;
                let abort_gate = self
                    .sessions
                    .lock()
                    .unwrap()
                    .get(id)
                    .map(|s| s.abort_gate.clone());
                let Some(abort_gate) = abort_gate else {
                    return Ok(json!({}));
                };
                let mut unconfirmed = abort_gate.lock().await;
                {
                    let sessions = self.sessions.lock().unwrap();
                    let Some(s) = sessions
                        .get(id)
                        .filter(|s| Arc::ptr_eq(&s.abort_gate, &abort_gate))
                    else {
                        return Ok(json!({}));
                    };
                    s.cancellation.send_modify(|rev| *rev += 1);
                }
                self.permissions
                    .lock()
                    .unwrap()
                    .retain(|_, pending| pending.session_id != id);
                *unconfirmed = true;
                self.abort_session(id).await?;
                *unconfirmed = false;
                Ok(json!({}))
            }
            "session/set_mode" | "session/set_model" | "session/set_config_option" => {
                self.configure(method, p).await
            }
            "_session/cd" => {
                let id = required(p, "sessionId")?;
                let dir = required(p, "directory")?;
                if !self.sessions.lock().unwrap().contains_key(id) {
                    return Err(missing());
                }
                match self
                    .kernel
                    .call(
                        AcpOperation::SessionCd,
                        json!({"sessionID":id,"directory":dir}),
                    )
                    .await
                {
                    Ok(r) => {
                        let mut response = json!({"success":true});
                        if let Some(previous) = r.get("previousDirectory") {
                            response["oldCwd"] = previous.clone();
                        }
                        if let Some(directory) = r.get("directory") {
                            response["newCwd"] = directory.clone();
                            if let Some(cwd) = directory.as_str().filter(|cwd| !cwd.is_empty())
                                && let Some(session) = self.sessions.lock().unwrap().get_mut(id)
                            {
                                session.cwd = cwd.into();
                                session.commands = Default::default();
                            }
                        }
                        Ok(response)
                    }
                    Err(e) => Ok(json!({"success":false,"error":e.to_string()})),
                }
            }
            _ => Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Method not found",
            )),
        }
    }
    async fn history(&self, id: &str, cwd: &str) -> io::Result<Value> {
        tokio::time::timeout(
            Duration::from_secs(5),
            self.kernel.call(
                AcpOperation::SessionMessages,
                json!({"sessionID":id,"directory":cwd}),
            ),
        )
        .await?
    }
    pub(crate) async fn open(
        &self,
        method: &str,
        p: &Value,
    ) -> io::Result<(Value, CommandRefresh)> {
        self.open_session(method, p, true).await
    }

    async fn open_session(
        &self,
        method: &str,
        p: &Value,
        replay_fork: bool,
    ) -> io::Result<(Value, CommandRefresh)> {
        let cwd = required(p, "cwd")?;
        let requested = match method {
            "session/new" => None,
            _ => Some(required(p, "sessionId")?),
        };
        let existing = requested.filter(|_| method != "session/fork");
        if existing.is_some_and(|id| self.closing.lock().unwrap().contains_key(id)) {
            return Err(io::Error::other("Core has not confirmed session shutdown"));
        }
        let cached = existing.and_then(|id| {
            self.sessions
                .lock()
                .unwrap()
                .get(id)
                .map(|s| (id, s.state.clone(), s.commands.clone(), s.cwd.clone()))
        });
        let (id, mut state, commands, directory, replay) = if let Some((id, state, commands, cwd)) =
            cached
        {
            let replay = if method == "session/load" {
                Some((self.history(id, &cwd).await?, cwd.clone()))
            } else {
                None
            };
            (id.to_owned(), state, commands, cwd, replay)
        } else {
            let lease = if let Some(id) = existing {
                self.kernel.claim_session(id)?
            } else {
                None
            };
            let configs = mcp(&p["mcpServers"], self.kernel.supports_mcp_sse());
            let config = optional(self.kernel.as_ref(), AcpOperation::ConfigGet, json!({})).await;
            let cli_mode = crate::env_access::ENVIRONMENT
                .var("ACP_PERMISSION_MODE")
                .ok();
            let allow_bypass = crate::env_access::ENVIRONMENT
                .var("CODEAGENT3_ACP_ALLOW_BYPASS_PERMISSIONS")
                .is_ok_and(|v| v == "true");
            let mode = p
                .pointer("/_meta/permissionMode")
                .and_then(Value::as_str)
                .or(cli_mode.as_deref())
                .or(allow_bypass.then_some("bypassPermissions"))
                .or_else(|| {
                    config
                        .pointer("/permissions/defaultMode")
                        .and_then(Value::as_str)
                })
                .unwrap_or("default");
            let session = if let Some(id) = requested {
                let params = json!({"sessionID":id,"directory":cwd});
                if method == "session/fork" {
                    self.kernel.call(AcpOperation::SessionFork, params).await?
                } else {
                    let result = tokio::time::timeout(
                        Duration::from_secs(5),
                        self.kernel.call(AcpOperation::SessionGet, params),
                    )
                    .await??;
                    if session_id(&result) != Some(id) {
                        return Err(missing());
                    }
                    result
                }
            } else {
                let mut metadata = p["_meta"].as_object().cloned().unwrap_or_default();
                if configs.as_object().is_some_and(|m| !m.is_empty()) {
                    metadata.insert("mcpServers".into(), configs.clone());
                }
                let directories = p
                    .get("additionalDirectories")
                    .filter(|v| v.is_array())
                    .cloned()
                    .or_else(|| {
                        let raw = crate::env_access::ENVIRONMENT
                            .var("CODEAGENT3_ACP_ADD_DIRS")
                            .ok()?;
                        serde_json::from_str::<Vec<String>>(&raw)
                            .ok()
                            .map(|dirs| json!(dirs))
                    });
                let mut args = json!({"directory":cwd,"permission_mode":mode});
                if let Some(directories) = directories {
                    // The Core permission listener consumes the top-level session/created params.
                    args["additionalDirectories"] = directories.clone();
                    metadata.insert("additionalDirectories".into(), directories);
                }
                if !metadata.is_empty() {
                    args["metadata"] = Value::Object(metadata);
                }
                self.kernel.call(AcpOperation::SessionCreate, args).await?
            };
            let id = session_id(&session)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing session ID"))?
                .to_owned();
            let lease = if existing.is_some() {
                lease
            } else {
                self.kernel.claim_session(&id)?
            };
            // Read history before publishing a loaded session or registering its MCP servers.
            let replay = match method {
                "session/load" => Some((self.history(&id, cwd).await?, cwd.to_owned())),
                "session/fork" if replay_fork => match self.history(&id, cwd).await {
                    Ok(messages) => Some((messages, cwd.to_owned())),
                    Err(error) => {
                        agent_telemetry::event!(Warn, "acp_history_read_failed");
                        tracing::warn!(kind = ?error.kind(), "acp_history_read_failed");
                        None
                    }
                },
                _ => None,
            };
            let mode = session["permission_mode"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or(mode);
            // 会话与 workspace 就绪后再取目录型快照，模型与命令列表才可见。
            let state = snapshot(self.kernel.as_ref(), cwd, mode, &id).await;
            for (name, config) in configs.as_object().into_iter().flatten() {
                let mut config = config.clone();
                config.as_object_mut().unwrap().remove("scope");
                optional(self.kernel.as_ref(), AcpOperation::McpAdd, json!({"directory":cwd,"mcpAddRequest":{"source":"config","name":name,"config":config,"persist":false,"sessionId":id}})).await;
            }
            let mut sessions = self.sessions.lock().unwrap();
            let session = sessions.entry(id.clone()).or_insert_with(|| Session {
                _lease: lease,
                cwd: cwd.into(),
                state: state.clone(),
                commands: Default::default(),
                gate: Default::default(),
                abort_gate: Default::default(),
                cancellation: watch::channel(0).0,
                turn: None,
                receipt: None,
                completion: None,
                decision_failure: None,
                reason: "end_turn",
                tools: Default::default(),
                children: Default::default(),
                subagent_tools: Default::default(),
                usage: [0; 4],
                usage_pushed: false,
                streamed_text: false,
                assistant_message: None,
                context_size: 200000,
                assistant_usage: None,
                assistant_model: None,
            });
            (
                id,
                state,
                session.commands.clone(),
                session.cwd.clone(),
                replay,
            )
        };
        if let Some((messages, cwd)) = replay {
            self.replay(&id, &cwd, &messages).await;
        }
        if matches!(method, "session/new" | "session/fork") {
            state["sessionId"] = json!(id);
        }
        Ok((
            state,
            CommandRefresh {
                id,
                cwd: directory,
                commands,
            },
        ))
    }

    pub(crate) async fn refresh_commands(&self, refresh: CommandRefresh) {
        let CommandRefresh { id, cwd, commands } = refresh;
        let list = commands
            .get_or_init(|| crate::session::available_commands(self.kernel.as_ref(), &cwd))
            .await;
        let Ok(slot) = self.tx.reserve().await else {
            return;
        };
        let sessions = self.sessions.lock().unwrap();
        if sessions
            .get(&id)
            .is_some_and(|s| Arc::ptr_eq(&s.commands, &commands))
        {
            slot.send(json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":id,"update":{"sessionUpdate":"available_commands_update","availableCommands":list}}}));
        }
    }
    async fn list(&self, p: &Value) -> io::Result<Value> {
        let params = if p["cwd"].is_string() {
            json!({"directory":p["cwd"]})
        } else {
            json!({})
        };
        let result = self.kernel.call(AcpOperation::SessionList, params).await?;
        let mut sessions = Vec::new();
        for s in array(
            result
                .get("sessions")
                .or_else(|| result.get("data"))
                .unwrap_or(&result),
        ) {
            let Some(cwd) = s["directory"].as_str().filter(|s| !s.is_empty()) else {
                continue;
            };
            let title = s["title"]
                .as_str()
                .or_else(|| s["summary"].as_str())
                .unwrap_or("")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            let mut item = json!({"sessionId":s["id"],"cwd":cwd,"title":if title.encode_utf16().count()>256 {let units=title.encode_utf16().take(255).collect::<Vec<_>>();format!("{}…",String::from_utf16_lossy(&units))}else{title}});
            let timestamp = ["updated", "created"]
                .iter()
                .find_map(|key| session_timestamp(&s["time"][key]))
                .unwrap_or_else(time::OffsetDateTime::now_utc);
            item["updatedAt"] = json!(format!(
                "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
                timestamp.year(),
                timestamp.month() as u8,
                timestamp.day(),
                timestamp.hour(),
                timestamp.minute(),
                timestamp.second(),
                timestamp.millisecond()
            ));
            sessions.push(item);
        }
        Ok(json!({"sessions":sessions}))
    }
    async fn configure(&self, method: &str, p: &Value) -> io::Result<Value> {
        let id = required(p, "sessionId")?;
        let (key, val) = match method {
            "session/set_mode" => ("mode", required(p, "modeId")?),
            "session/set_model" => ("model", required(p, "modelId")?),
            _ => (required(p, "configId")?, required(p, "value")?),
        };
        let cwd = self
            .sessions
            .lock()
            .unwrap()
            .get(id)
            .ok_or_else(missing)?
            .cwd
            .clone();
        let (op, params) = match key {
            "mode" => (
                AcpOperation::SessionUpdate,
                json!({"sessionID":id,"directory":cwd,"permission_mode":val}),
            ),
            "model" => {
                let (provider, model) = val.split_once('/').unwrap_or(("", val));
                (
                    AcpOperation::SessionSelectModel,
                    json!({"sessionID":id,"selection":{"kind":"fixed","model":{"provider_id":provider,"model_id":model}}}),
                )
            }
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "unknown session configId",
                ));
            }
        };
        tokio::time::timeout(Duration::from_secs(5), self.kernel.call(op, params)).await??;
        let mut sessions = self.sessions.lock().unwrap();
        let s = sessions.get_mut(id).ok_or_else(missing)?;
        match key {
            "mode" => s.state["modes"]["currentModeId"] = json!(val),
            "model" => s.state["models"]["currentModelId"] = json!(val),
            _ => {}
        }
        for opt in s.state["configOptions"]
            .as_array_mut()
            .into_iter()
            .flatten()
        {
            if opt["id"] == key {
                opt["currentValue"] = json!(val);
            }
        }
        Ok(if method == "session/set_config_option" {
            json!({"configOptions":s.state["configOptions"]})
        } else {
            json!({})
        })
    }
    async fn prompt(&self, p: &Value) -> io::Result<Value> {
        let id = required(p, "sessionId")?;
        let (gate, abort_gate, mut cancel) = {
            let map = self.sessions.lock().unwrap();
            let s = map.get(id).ok_or_else(missing)?;
            (
                s.gate.clone(),
                s.abort_gate.clone(),
                s.cancellation.subscribe(),
            )
        };
        if self.input_closed.load(std::sync::atomic::Ordering::Acquire) {
            return Ok(stopped("cancelled"));
        }
        let _turn = tokio::select! {biased;_=cancel.changed()=>return Ok(stopped("cancelled")),guard=gate.lock()=>guard};
        tokio::select! {biased; _=cancel.changed()=>return Ok(stopped("cancelled")), guard=abort_gate.lock()=>{if *guard { return Err(io::Error::other("Core has not acknowledged session cancellation")); }}}
        let mut parts = prompt_parts(&p["prompt"])?;
        if parts.is_empty() {
            return Ok(stopped("end_turn"));
        }
        // Text-only input is coalesced into one part. Never execute a command
        // from the text portion of a multimodal prompt.
        if parts.len() > 1 && !self.kernel.supports_image_prompts() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Core does not support image prompts",
            ));
        }
        if parts.len() == 1
            && let Some(line) = parts
                .first()
                .and_then(|p| p["text"].as_str())
                .map(str::trim)
                .filter(|v| v.starts_with('/'))
        {
            use core_runtime_services::acp::AcpCommandOutcome;
            let outcome = tokio::select! {biased;_=cancel.changed()=>return Ok(stopped("cancelled")),r=self.command(id,line)=>r?};
            match outcome {
                AcpCommandOutcome::Text(text) => {
                    self.text(id, &text).await;
                    return Ok(stopped("end_turn"));
                }
                AcpCommandOutcome::Submit(text) => parts = vec![json!({"type":"text","text":text})],
                AcpCommandOutcome::NewSession {
                    id: new_id,
                    message,
                } => {
                    self.copy_session(id, new_id.clone())?;
                    if let Some(msg) = message.filter(|s| !s.is_empty()) {
                        self.text(id, &msg).await;
                    }
                    let mut reply = stopped("end_turn");
                    reply["_meta"]["codeAgentCLI"] = json!({"sessionId":new_id});
                    return Ok(reply);
                }
                AcpCommandOutcome::Unhandled => {}
            }
        }
        let mut failure = self.event_failure.lock().unwrap().subscribe();
        if let Some(message) = failure.borrow_and_update().as_ref() {
            return Err(io::Error::other(message.clone()));
        }
        let (decision_failure, mut decision_error) = watch::channel(None);
        let (complete, done) = oneshot::channel();
        let (received, receipt_ready) = watch::channel(false);
        let args = {
            let mut map = self.sessions.lock().unwrap();
            let s = map.get_mut(id).ok_or_else(missing)?;
            s.turn = Some(PromptState::Submitting);
            s.receipt = Some(receipt_ready);
            s.completion = Some(complete);
            s.decision_failure = Some(decision_failure.clone());
            s.reason = "end_turn";
            s.usage = [0; 4];
            s.usage_pushed = false;
            s.streamed_text = false;
            s.assistant_message = None;
            s.context_size = 200000;
            s.assistant_usage = None;
            s.assistant_model = None;
            let mut args =
                json!({"sessionID":id,"directory":s.cwd,"parts":parts,"format":{"type":"text"}});
            if let Some((provider, model)) = s.state["models"]["currentModelId"]
                .as_str()
                .and_then(|s| s.split_once('/'))
            {
                args["model"] = json!({"providerID":provider,"modelID":model});
            }
            args
        };
        let result = tokio::select! {biased;
            _=cancel.changed()=>Ok(stopped("cancelled")),
            _=failure.changed()=>{let mut unconfirmed = abort_gate.lock().await; *unconfirmed = self.abort_session(id).await.is_err(); Err(io::Error::other(failure.borrow().clone().unwrap_or_default()))},
            Ok(())=decision_error.changed()=>{let mut unconfirmed = abort_gate.lock().await; *unconfirmed = self.abort_session(id).await.is_err(); Err(io::Error::other(decision_error.borrow().clone().unwrap_or_default()))},
            r=async{
                let value = self.kernel.call(AcpOperation::PromptAsync,args).await?;
                if value["status"] == "queued" {
                    // This receipt belongs to a future turn. Do not relay the
                    // current owner's events or inject synthetic assistant text.
                    if let Some(s) = self.sessions.lock().unwrap().get_mut(id) {
                        s.turn = None;
                    }
                    return Ok(stopped("end_turn"));
                }
                if let Some(s) = self.sessions.lock().unwrap().get_mut(id) {
                    let run = value["prompt_id"].as_str().filter(|s| !s.is_empty());
                    s.turn = Some(PromptState::Started(run.map(str::to_owned)));
                }
                received.send_replace(true);
                done.await.map_err(io::Error::other)?
            }=>r
        };
        let fallback = {
            let mut map = self.sessions.lock().unwrap();
            map.get_mut(id)
                .filter(|s| Arc::ptr_eq(&s.gate, &gate))
                .and_then(|s| {
                    if result.is_err() && matches!(s.turn, Some(PromptState::Submitting)) {
                        s.turn = None;
                    }
                    s.receipt = None;
                    s.completion.take();
                    s.decision_failure.take();
                    (!s.streamed_text
                        && result
                            .as_ref()
                            .is_ok_and(|v| v["stopReason"] != "cancelled"))
                    .then(|| {
                        s.assistant_message
                            .take()
                            .map(|message| (s.cwd.clone(), message))
                    })
                    .flatten()
                })
        };
        self.permissions
            .lock()
            .unwrap()
            .retain(|_, pending| !pending.turn.same_channel(&decision_failure));
        if let Some((cwd, message)) = fallback {
            tokio::select! {biased;_=cancel.changed()=>return Ok(stopped("cancelled")),()=self.last_assistant(id,&cwd,&message)=>{}}
        }
        result
    }
    async fn abort_session(&self, id: &str) -> io::Result<()> {
        if !self
            .sessions
            .lock()
            .unwrap()
            .get(id)
            .is_some_and(|s| s.turn.is_some())
        {
            return Ok(());
        }
        tokio::time::timeout(
            Duration::from_secs(3),
            self.kernel
                .call(AcpOperation::SessionAbort, json!({"sessionID":id})),
        )
        .await??;
        if let Some(s) = self.sessions.lock().unwrap().get_mut(id) {
            s.turn = None;
        }
        Ok(())
    }
    pub(crate) async fn close(&self) {
        let ids: Vec<_> = self
            .sessions
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, session)| session.turn.is_some())
            .map(|(id, _)| id.clone())
            .collect();
        join_all(ids.iter().map(|id| self.abort_session(id))).await;
    }
}
