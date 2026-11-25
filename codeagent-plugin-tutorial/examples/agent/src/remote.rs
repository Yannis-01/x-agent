use crate::{Message, ToolCall, model::Action};
use http::{HeaderValue, Request, Uri, header};
use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use hyper_util::{
    client::legacy::{Client, connect::HttpConnector},
    rt::TokioExecutor,
};
use serde_json::{Value, json};
use std::{io, time::Duration};

const ENDPOINT: &str = "https://ai.common.plus/v1/responses";
const MODEL: &str = "gpt-6.2-sol";
const MAX_STREAM: usize = 2 * 1024 * 1024;
const MAX_EVENT: usize = 256 * 1024;

pub struct RemoteModel {
    client: Client<HttpsConnector<HttpConnector>, Full<Bytes>>,
    authorization: HeaderValue,
    endpoint: Uri,
}

impl RemoteModel {
    pub fn from_env() -> io::Result<Self> {
        let key = std::env::var("CODEAGENT_TUTORIAL_API_KEY")
            .map_err(|_| io::Error::other("pass --token <TOKEN> or set CODEAGENT_TUTORIAL_API_KEY (use --mock to run offline)"))?;
        Self::with_token(&key)
    }

    pub fn with_token(token: &str) -> io::Result<Self> {
        Self::new(token, ENDPOINT.parse().expect("valid tutorial endpoint"))
    }

    fn new(key: &str, endpoint: Uri) -> io::Result<Self> {
        if key.is_empty() || key.bytes().any(|byte| !byte.is_ascii_graphic()) {
            return Err(io::Error::other("invalid model API key"));
        }
        let mut authorization = HeaderValue::from_str(&format!("Bearer {key}"))
            .map_err(|_| io::Error::other("invalid model API key"))?;
        authorization.set_sensitive(true);
        let connector = HttpsConnectorBuilder::new()
            .with_native_roots()
            .map_err(|_| io::Error::other("could not load TLS root certificates"))?
            .https_only()
            .enable_http1()
            .build();
        Ok(Self {
            client: Client::builder(TokioExecutor::new()).build(connector),
            authorization,
            endpoint,
        })
    }

    pub(crate) async fn next(
        &self,
        messages: &[Message],
        can_edit: bool,
        host_bash: bool,
    ) -> io::Result<Action> {
        self.complete(
            request_body(messages, can_edit, host_bash),
            can_edit,
            host_bash,
        )
        .await
    }

    /// Verify basic Responses API access without sending workspace data or tool definitions.
    pub async fn check(&self) -> io::Result<()> {
        let body = responses_request(
            "Answer briefly.",
            vec![input_message("user", "Reply with OK.")],
        );
        match self.complete(body, false, false).await? {
            Action::Final(_) => Ok(()),
            Action::Tool { .. } => Err(io::Error::other("unexpected tool call in model check")),
        }
    }

    async fn complete(&self, body: Value, can_edit: bool, host_bash: bool) -> io::Result<Action> {
        let request = Request::post(self.endpoint.clone())
            .header(header::AUTHORIZATION, self.authorization.clone())
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ACCEPT, "text/event-stream")
            .body(Full::new(Bytes::from(body.to_string())))
            .map_err(|_| io::Error::other("invalid model request"))?;
        tokio::time::timeout(Duration::from_secs(60), async {
            let response = self
                .client
                .request(request)
                .await
                .map_err(|_| io::Error::other("model connection failed"))?;
            if !response.status().is_success() {
                // Error bodies may contain sensitive information; do not replay them.
                return Err(http_error(
                    &self.endpoint,
                    response.status(),
                    response.headers(),
                ));
            }
            let request_id = request_id(response.headers()).map(str::to_owned);
            let mut body = response.into_body();
            let mut decoder = ResponsesStream {
                host_bash,
                ..Default::default()
            };
            let result = async {
                while let Some(frame) = body.frame().await {
                    let frame = frame.map_err(|_| {
                        io::Error::other(format!(
                            "model response stream read failed after {} bytes",
                            decoder.received
                        ))
                    })?;
                    if let Ok(bytes) = frame.into_data() {
                        if let Some(action) = decoder.push(&bytes, can_edit)? {
                            return Ok(action);
                        }
                    }
                }
                Err(decoder.unfinished())
            }
            .await;
            result.map_err(|error| match request_id {
                Some(id) => io::Error::new(error.kind(), format!("{error} (request ID: {id})")),
                None => error,
            })
        })
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "model request timed out"))?
    }
}

fn http_error(endpoint: &Uri, status: http::StatusCode, headers: &http::HeaderMap) -> io::Error {
    let mut message = format!(
        "model {MODEL} at {endpoint} returned HTTP {}",
        status.as_u16()
    );
    if let Some(id) = request_id(headers) {
        message.push_str(&format!(" (request ID: {id})"));
    }
    io::Error::other(message)
}

fn request_id(headers: &http::HeaderMap) -> Option<&str> {
    headers
        .get("x-request-id")
        .and_then(|value| value.to_str().ok())
        .filter(|id| {
            !id.is_empty()
                && id.len() <= 96
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        })
}

fn request_body(messages: &[Message], can_edit: bool, host_bash: bool) -> Value {
    let mut instructions = Vec::new();
    let mut input = Vec::new();
    for message in messages {
        match message {
            Message::System(text) => instructions.push((*text).to_owned()),
            Message::Skill {
                name,
                instructions: text,
            } => instructions.push(format!("Tutorial skill {name}:\n{text}")),
            Message::User(text) => input.push(input_message("user", text)),
            Message::Assistant(text) => input.push(input_message("assistant", text)),
            Message::Call { id, tool } => {
                let (name, arguments) = wire_tool(tool);
                input.push(json!({"type":"function_call","call_id":id,"name":name,"arguments":arguments.to_string()}));
            }
            Message::Result { id, outcome } => {
                let output = match outcome {
                    Ok(text) => json!({"ok":true,"output":text}),
                    Err(error) => json!({"ok":false,"error":error}),
                };
                input.push(
                    json!({"type":"function_call_output","call_id":id,"output":output.to_string()}),
                );
            }
        }
    }
    let mut tools = vec![
        definition(
            "list_tree",
            "List the directory tree of the workspace root.",
            &[],
        ),
        definition(
            "system_time",
            "Read the host clock as a UTC RFC 3339 timestamp.",
            &[],
        ),
        definition(
            "search",
            "Find workspace files containing literal text; returns relative paths.",
            &["query"],
        ),
        definition(
            "read",
            "Read a UTF-8 file at a workspace-relative path.",
            &["path"],
        ),
    ];
    if can_edit {
        let mut bash = definition(
            "bash",
            "Run pwd or ls in the temporary demo workspace. No flags or arbitrary shell scripts.",
            &["command"],
        );
        if host_bash {
            bash["description"] = json!(
                "Run an installed host command by name with an array of separate arguments. Use executable names, not a combined shell command line."
            );
            bash["parameters"]["properties"]["args"] =
                json!({"type":"array","items":{"type":"string"},"maxItems":32});
            bash["parameters"]["required"] = json!(["command", "args"]);
        } else {
            bash["parameters"]["properties"]["command"]["enum"] = json!(["pwd", "ls"]);
        }
        tools.push(bash);
        tools.push(definition(
            "edit",
            "Replace one exact occurrence in a file in the temporary demo workspace.",
            &["path", "old", "new"],
        ));
    }
    let mut body = responses_request(&instructions.join("\n\n"), input);
    body["tools"] = json!(tools);
    body["parallel_tool_calls"] = json!(false);
    body
}

fn responses_request(instructions: &str, input: Vec<Value>) -> Value {
    json!({"model":MODEL,"instructions":instructions,"input":input,"stream":true,"store":false})
}

fn input_message(role: &str, text: &str) -> Value {
    json!({"role":role,"content":text})
}

fn definition(name: &str, description: &str, fields: &[&str]) -> Value {
    let properties: serde_json::Map<_, _> = fields
        .iter()
        .map(|field| (field.to_string(), json!({"type":"string"})))
        .collect();
    json!({"type":"function","name":name,"description":description,"parameters":{
        "type":"object","properties":properties,"required":fields,"additionalProperties":false
    }})
}

fn wire_tool(tool: &ToolCall) -> (&'static str, Value) {
    match tool {
        ToolCall::Bash { command } => ("bash", json!({"command":command})),
        ToolCall::BashExec { command, args } => ("bash", json!({"command":command,"args":args})),
        ToolCall::ListTree => ("list_tree", json!({})),
        ToolCall::SystemTime => ("system_time", json!({})),
        ToolCall::Search { query } => ("search", json!({"query":query})),
        ToolCall::Read { path } => ("read", json!({"path":path})),
        ToolCall::Edit { path, old, new } => ("edit", json!({"path":path,"old":old,"new":new})),
    }
}

#[derive(Default)]
struct ResponsesStream {
    host_bash: bool,
    received: usize,
    event_size: usize,
    line: Vec<u8>,
    data: Vec<u8>,
}

impl ResponsesStream {
    fn push(&mut self, chunk: &[u8], can_edit: bool) -> io::Result<Option<Action>> {
        for part in chunk.split_inclusive(|&byte| byte == b'\n') {
            self.received += part.len();
            if self.received > MAX_STREAM {
                return Err(io::Error::other(format!(
                    "model response stream exceeded 2 MiB ({} bytes)",
                    self.received
                )));
            }
            self.event_size += part.len();
            if self.event_size > MAX_EVENT {
                return Err(io::Error::other("model SSE event exceeded 256 KiB"));
            }
            self.line.extend_from_slice(part);
            if !part.ends_with(b"\n") {
                continue;
            }
            let line = &self.line[..self.line.len() - 1];
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            if line.is_empty() {
                self.event_size = 0;
                if !self.data.is_empty() && self.data != b"[DONE]\n" {
                    let event: Value = serde_json::from_slice(&self.data)
                        .map_err(|_| io::Error::other("malformed model SSE event"))?;
                    match event["type"].as_str() {
                        Some("response.completed") => {
                            return parse_completed(&event["response"], can_edit, self.host_bash)
                                .map(Some);
                        }
                        Some("response.failed" | "response.incomplete" | "error") => {
                            return Err(io::Error::other(
                                "Responses stream reported a failed or incomplete response",
                            ));
                        }
                        None => return Err(io::Error::other("model SSE event has no type")),
                        _ => {}
                    }
                }
                self.data.clear();
            } else if let Some(value) = line.strip_prefix(b"data:") {
                self.data
                    .extend_from_slice(value.strip_prefix(b" ").unwrap_or(value));
                self.data.push(b'\n');
            }
            self.line.clear();
        }
        Ok(None)
    }

    fn unfinished(&self) -> io::Error {
        io::Error::other(format!(
            "Responses stream ended without response.completed ({} bytes)",
            self.received
        ))
    }
}

#[cfg(test)]
fn parse_response(bytes: &[u8], can_edit: bool) -> io::Result<Action> {
    let mut decoder = ResponsesStream::default();
    decoder
        .push(bytes, can_edit)?
        .ok_or_else(|| decoder.unfinished())
}

fn parse_completed(response: &Value, can_edit: bool, host_bash: bool) -> io::Result<Action> {
    let invalid = || io::Error::other("unsupported or malformed Responses output");
    if response["status"] != "completed" {
        return Err(invalid());
    }
    let mut calls = Vec::new();
    let mut text = Vec::new();
    for item in response["output"].as_array().ok_or_else(invalid)? {
        match item["type"].as_str() {
            Some("reasoning") => {}
            Some("function_call") => calls.push(item),
            Some("message") if item["role"] == "assistant" => {
                for part in item["content"].as_array().ok_or_else(invalid)? {
                    match part["type"].as_str() {
                        Some("output_text") => {
                            text.push(part["text"].as_str().ok_or_else(invalid)?)
                        }
                        Some("refusal") => {
                            return Err(io::Error::other("model refused the request"));
                        }
                        _ => return Err(invalid()),
                    }
                }
            }
            _ => return Err(invalid()),
        }
    }
    match calls.as_slice() {
        [] if text.iter().any(|text| !text.trim().is_empty()) => Ok(Action::Final(text.join("\n"))),
        [function] => {
            let id = function["call_id"]
                .as_str()
                .filter(|id| {
                    !id.is_empty() && id.len() <= 128 && id.bytes().all(|b| b.is_ascii_graphic())
                })
                .ok_or_else(invalid)?;
            let args: Value =
                serde_json::from_str(function["arguments"].as_str().ok_or_else(invalid)?)
                    .map_err(|_| io::Error::other("invalid model tool arguments"))?;
            let object = args.as_object().ok_or_else(invalid)?;
            let field = |name| {
                object
                    .get(name)
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .ok_or_else(invalid)
            };
            let tool = match function["name"].as_str() {
                Some("bash") if can_edit && host_bash && object.len() == 2 => {
                    let command = field("command")?;
                    let args = object
                        .get("args")
                        .and_then(Value::as_array)
                        .ok_or_else(invalid)?;
                    if args.len() > 32 {
                        return Err(invalid());
                    }
                    let args: Vec<String> = args
                        .iter()
                        .map(|arg| arg.as_str().map(str::to_owned).ok_or_else(invalid))
                        .collect::<io::Result<_>>()?;
                    crate::tools::validate_bash_args(&command, &args)?;
                    ToolCall::BashExec { command, args }
                }
                Some("bash") if can_edit && !host_bash && object.len() == 1 => {
                    let command = field("command")?;
                    if !matches!(command.as_str(), "pwd" | "ls") {
                        return Err(io::Error::other("bash supports only pwd and ls"));
                    }
                    ToolCall::Bash { command }
                }
                Some("list_tree") if object.is_empty() => ToolCall::ListTree,
                Some("system_time") if object.is_empty() => ToolCall::SystemTime,
                Some("search") if object.len() == 1 => ToolCall::Search {
                    query: field("query")?,
                },
                Some("read") if object.len() == 1 => ToolCall::Read {
                    path: field("path")?,
                },
                Some("edit") if can_edit && object.len() == 3 => ToolCall::Edit {
                    path: field("path")?,
                    old: field("old")?,
                    new: field("new")?,
                },
                _ => {
                    return Err(io::Error::other(
                        "model requested an unavailable tool or invalid arguments",
                    ));
                }
            };
            Ok(Action::Tool {
                id: Some(id.to_owned()),
                tool,
            })
        }
        _ => Err(invalid()),
    }
}

#[cfg(test)]
#[path = "../tests/unit/remote.rs"]
mod tests;
