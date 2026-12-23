//! 黑盒：真实回环模型经 v2 端点驱动一次 `Agent` 工具派发，子代理真跑一轮并回传结果。
//!
//! 与 `session_attachment_injection.rs` 同一形态：起真实的 `LocalService`（全部内置插件、真实
//! 转录落盘、真实工具运行时），模型是一个真实监听的回环 Chat Completions 夹具——不是进程内的
//! 模型替身，服务必须真正按 OpenAI 协议发出推理请求。夹具按请求内容应答：
//!
//! 1. 父回合第一次推理 → 回一个 `Agent` 工具调用（`run_in_background: false`，同步形态）；
//! 2. 子代理同步派发后的第一次推理 → 回一段文本，子会话因此收场；
//! 3. 父回合带着工具结果继续 → 回最终文本。
//!
//! 断言只落在四个外部面：模型实际收到的请求顺序与内容、父会话消息接口、子会话消息接口，
//! 以及磁盘上父会话目录里的 `subagents/agent-*.jsonl`。
//!
//! 这一层覆盖的是「模型发起派发 → 子会话真跑一轮 → 结果作为工具结果回传 → 父回合收尾」
//! 的整条链，而不是子代理插件的路由分支；后者由 `codeagent-plugin-subagent` 的契约级用例覆盖。

use codeagent_plugin_model_providers::LoopbackModelProvider;
use core_bootstrap::LocalService;
use serde_json::{Value, json};
use std::{
    io,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::oneshot,
    time::timeout,
};

const AUTH: &str = "subagent-dispatch-blackbox";
/// 转录存储只接受 UUID 形状的会话 ID。
const PARENT: &str = "44444444-4444-4444-8444-444444444444";
const DEADLINE: Duration = Duration::from_secs(60);
/// 父会话的用户输入。
const PROMPT: &str = "dispatch a subagent";
/// 模型在 `Agent` 工具调用里给出的任务说明；子会话只应当看到这一句。
const CHILD_TASK: &str = "do the sub task";
/// 子代理的最终正文，会作为父回合的工具结果。
const CHILD_REPLY: &str = "sub done";
/// 父回合的最终正文。
const PARENT_REPLY: &str = "parent done";
/// 模型给出的工具调用标识：父会话消息接口里应当能读到同一个值。
const CALL_ID: &str = "call-agent-1";
/// 回环目录里的模型：父会话与子会话都解析到它。
const MODEL: &str = "model-a";

/// 记录回环模型服务收到的每一次请求。
#[derive(Default)]
struct ModelCalls(Mutex<Vec<Value>>);

impl ModelCalls {
    /// 当前已记录请求的拷贝，按到达顺序。
    fn snapshot(&self) -> Vec<Value> {
        self.0.lock().unwrap().clone()
    }
}

/// 在本进程里应答模型请求：记下请求体，再按请求内容回一份脚本化的答复。
async fn serve_model(listener: TcpListener, calls: Arc<ModelCalls>) {
    while let Ok((socket, _)) = listener.accept().await {
        let calls = Arc::clone(&calls);
        tokio::spawn(async move {
            if let Err(error) = answer(socket, &calls).await {
                eprintln!("the loopback model could not answer a request: {error}");
            }
        });
    }
}

/// 读一次完整的 HTTP/1.1 请求体，按脚本应答，然后关闭连接。
async fn answer(socket: TcpStream, calls: &ModelCalls) -> io::Result<()> {
    let mut socket = socket;
    let body = read_body(&mut socket).await?;
    let request: Value =
        serde_json::from_slice(&body).map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?;
    calls.0.lock().unwrap().push(request.clone());
    let reply = reply_for(&request);
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{reply}",
        reply.len()
    );
    socket.write_all(response.as_bytes()).await?;
    socket.flush().await
}

/// 请求头与请求体可能一起进入缓冲区，所以从同一个读取器里读。
async fn read_body(socket: &mut TcpStream) -> io::Result<Vec<u8>> {
    let mut reader = BufReader::new(&mut *socket);
    let mut line = String::new();
    reader.read_line(&mut line).await?;
    if line.trim_end() != "POST /v1/chat/completions HTTP/1.1" {
        return Err(io::Error::from(io::ErrorKind::InvalidData));
    }
    let mut length = None;
    loop {
        line.clear();
        if reader.read_line(&mut line).await? == 0 {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
        }
        if line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.trim().eq_ignore_ascii_case("content-length")
        {
            length = Some(
                value
                    .trim()
                    .parse::<usize>()
                    .map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?,
            );
        }
    }
    let mut body = vec![0_u8; length.ok_or_else(|| io::Error::from(io::ErrorKind::InvalidData))?];
    reader.read_exact(&mut body).await?;
    Ok(body)
}

/// 本用例触发的一段业务推理。旁路调用（健康探测、标题生成、经验记忆提取等）不在其中。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Call {
    /// 父回合第一次推理：模型在这里发起 `Agent` 工具调用。
    ParentPrompt,
    /// 子代理的第一次（也是唯一一次）推理：只收到任务说明。
    ChildTask,
    /// 父回合带着工具结果继续：结果正文就是子代理的最终答复。
    ParentContinuation,
}

/// 自动记忆提取请求携带的内部标记前缀（与 `memory-management` 的
/// `memory_extraction::EXTRACTION_MARKER_PREFIX` 同一约定）。
///
/// 这类旁路请求也带工具清单，且提示词里嵌着父会话轨迹（包含 `PROMPT`），仅按最后一条消息会
/// 被误判成父回合请求；识别标记后直接排除。
const MEMORY_EXTRACTION_MARKER: &str = "<!-- codeagent-memory-extraction:v1";

/// 按「最后一条消息」判定一段推理属于哪一步；旁路调用返回 `None`。
///
/// 同步派发在父回合里阻塞，所以三步严格串行；内容判定比请求计数更稳：子会话只看得到任务
/// 说明，父回合的最后一次推理只看得到工具结果，而标题、记忆提取这类旁路调用两者都不匹配。
fn classify(request: &Value) -> Option<Call> {
    if request_mentions(request, MEMORY_EXTRACTION_MARKER) {
        return None;
    }
    let last = last_message(request)?;
    let role = last["role"].as_str().unwrap_or_default();
    let content = last["content"].as_str().unwrap_or_default();
    // 工具结果正文是「the subagent's agent_id is <id>\\n<子代理回复>」，按回复结尾识别续跑。
    if role == "tool" && content.ends_with(CHILD_REPLY) {
        return Some(Call::ParentContinuation);
    }
    if role == "user" && content.contains(CHILD_TASK) && !request_mentions(request, PROMPT) {
        return Some(Call::ChildTask);
    }
    if role == "user" && content.contains(PROMPT) && !has_tool_messages(request) {
        return Some(Call::ParentPrompt);
    }
    None
}

/// 请求里是否已经有工具结果：区分「父回合第一次推理」与「带工具结果继续」。
fn has_tool_messages(request: &Value) -> bool {
    request["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|message| message["role"] == "tool")
}

/// 按请求内容给出这一轮的答复。
///
/// 只有三步业务推理有脚本化答复；其余带工具的调用（旁路生成）一律回纯文本，避免把
/// `Agent` 工具调用注入到别的代理循环里。
fn reply_for(request: &Value) -> String {
    if is_probe(request) || !has_tools(request) {
        return text_reply("ok");
    }
    match classify(request) {
        Some(Call::ParentContinuation) => text_reply(PARENT_REPLY),
        Some(Call::ChildTask) => text_reply(CHILD_REPLY),
        Some(Call::ParentPrompt) => agent_call_reply(),
        None => text_reply("ok"),
    }
}

/// 健康探测：一条合成的用户消息，且请求不带工具。
fn is_probe(request: &Value) -> bool {
    let messages = request["messages"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    messages.len() == 1
        && messages[0]["role"] == "user"
        && messages[0]["content"] == "OK"
        && !has_tools(request)
}

/// 请求是否带了工具清单：结构化路径的必要条件，也是区分业务请求与旁路调用的依据。
fn has_tools(request: &Value) -> bool {
    request["tools"]
        .as_array()
        .is_some_and(|tools| !tools.is_empty())
}

/// 请求的最后一条消息：这一轮真正驱动模型的那句话 / 那个工具结果。
fn last_message(request: &Value) -> Option<&Value> {
    request["messages"]
        .as_array()
        .and_then(|messages| messages.last())
}

/// 请求里是否有一句话包含给定文本（系统段、用户输入与工具结果都算）。
fn request_mentions(request: &Value, text: &str) -> bool {
    request["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|message| message["content"].as_str())
        .any(|content| content.contains(text))
}

/// 纯文本答复：`finish_reason` 是 `stop`，正文在 `message.content` 里。
fn text_reply(text: &str) -> String {
    json!({
        "choices": [{
            "message": {"role": "assistant", "content": text},
            "finish_reason": "stop",
        }],
        "usage": {"prompt_tokens": 3, "completion_tokens": 2, "total_tokens": 5},
    })
    .to_string()
}

/// 工具调用答复：`finish_reason` 是 `tool_calls`，正文为空。
fn agent_call_reply() -> String {
    let arguments = json!({
        "description": "sub task",
        "prompt": CHILD_TASK,
        "run_in_background": false,
    })
    .to_string();
    json!({
        "choices": [{
            "message": {
                "role": "assistant",
                "content": null,
                "tool_calls": [{
                    "id": CALL_ID,
                    "type": "function",
                    "function": {"name": "Agent", "arguments": arguments},
                }],
            },
            "finish_reason": "tool_calls",
        }],
        "usage": {"prompt_tokens": 11, "completion_tokens": 7, "total_tokens": 18},
    })
    .to_string()
}

/// 真实服务与它依赖的临时环境。
///
/// 服务与模型夹具都在 [`Running::shutdown`] 里显式停止；数据目录由本结构持有，用例结束才删除。
struct Running {
    /// 服务数据目录：会话、转录与子代理台账都落在它下面。
    data: tempfile::TempDir,
    /// 父会话的工作目录，作为 `POST /session?directory=` 的作用域。
    work: PathBuf,
    /// 真实 HTTP 监听地址。
    address: SocketAddr,
    /// 回环模型收到的全部请求。
    calls: Arc<ModelCalls>,
    /// 停止服务的信号；`shutdown` 取走后不再可用。
    stop: Option<oneshot::Sender<()>>,
    /// 服务任务的句柄，`shutdown` 等它收场。
    server: tokio::task::JoinHandle<io::Result<()>>,
    /// 回环模型应答任务的句柄。
    model: tokio::task::JoinHandle<()>,
}

/// 起真实服务：全部内置插件、真实转录落盘、记录请求的回环模型。
async fn start() -> Running {
    let data = tempfile::tempdir().unwrap();
    let work = data.path().join("work");
    std::fs::create_dir(&work).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    // 地址要在把监听器交给应答任务之前取：任务持有它的所有权。
    let model_address = listener.local_addr().unwrap();
    let calls = Arc::new(ModelCalls::default());
    let model = tokio::spawn(serve_model(listener, Arc::clone(&calls)));

    let service = LocalService::open(data.path(), "127.0.0.1:0".parse().unwrap(), AUTH)
        .await
        .unwrap();
    let address = service.local_addr().unwrap();
    // 与 `--model-address` 同一条生产路径：发布结构化适配器，模型的工具调用才会被执行。
    // `serve_with_model_catalog` 里的 `LoopbackModelProvider` 是 legacy 适配器，带工具的
    // 结构化请求会在传输前被拒绝。
    let provider = LoopbackModelProvider::new(model_address, MODEL, Some("key-a"))
        .unwrap()
        .with_dispatch_fingerprint(None);
    let gateway = service.artifact_gateway();
    let (stop, stopped) = oneshot::channel();
    let server = tokio::spawn(
        service.serve_with_loopback_model(provider, gateway, None, async {
            let _ = stopped.await;
        }),
    );

    let running = Running {
        data,
        work,
        address,
        calls,
        stop: Some(stop),
        server,
        model,
    };
    running.wait_until_ready().await;
    running
}

impl Running {
    /// 服务开始监听后会话路由仍在装配；列表接口可用即视为就绪。
    async fn wait_until_ready(&self) {
        timeout(DEADLINE, async {
            loop {
                if self.get("/api/v1/session").await.0 == 200 {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the session routes did not become ready");
    }

    /// 以给定的工作目录建父会话：权限模式放开，工具调用不进入审批。
    async fn create_parent(&self) {
        let query: String =
            form_urlencoded::byte_serialize(self.work.to_string_lossy().as_bytes()).collect();
        let (status, created) = self
            .request(
                "POST",
                &format!("/api/v2/session?directory={query}"),
                Some(json!({"sessionId": PARENT, "permission_mode": "bypassPermissions"})),
            )
            .await;
        assert_eq!(status, 200, "the parent session is created: {created}");
        assert_eq!(created["id"], PARENT);
    }

    /// 发送一次用户输入并等到会话回到空闲。
    ///
    /// 这里不带模型：固定目录只有一条路由，父会话取部署默认值，子会话随后继承同一份。
    async fn prompt_and_wait(&self) {
        let (status, receipt) = self
            .request(
                "POST",
                &format!("/api/v2/session/{PARENT}/prompt_async"),
                Some(json!({"parts": [{"type": "text", "text": PROMPT}]})),
            )
            .await;
        assert_eq!(status, 202, "the prompt is accepted: {receipt}");
        self.wait_until_idle().await;
    }

    /// 轮询会话状态直到 `idle`：一次 Turn（含同步子代理）收场后才会变空闲。
    async fn wait_until_idle(&self) {
        timeout(DEADLINE, async {
            loop {
                let (status, states) = self.get("/api/v2/session/status").await;
                assert_eq!(status, 200, "the status endpoint answers: {states}");
                if states[PARENT]["type"] == "idle" {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the parent session did not become idle");
    }

    /// 发一次带鉴权的 GET，返回状态码与 JSON 响应体。
    async fn get(&self, path: &str) -> (u16, Value) {
        self.request("GET", path, None).await
    }

    /// 最小 HTTP/1.1 客户端：每个连接只发一个请求，随后关闭。
    async fn request(&self, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
        let address = self.address;
        timeout(DEADLINE, async move {
            let mut socket = TcpStream::connect(address).await.unwrap();
            let body = body.map_or_else(String::new, |value| value.to_string());
            let message = format!(
                "{method} {path} HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {AUTH}\r\n\
                 Content-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(message.as_bytes()).await.unwrap();
            let mut response = Vec::new();
            socket.read_to_end(&mut response).await.unwrap();
            let text = String::from_utf8_lossy(&response);
            let (headers, body) = text.split_once("\r\n\r\n").unwrap();
            let status = headers.split_whitespace().nth(1).unwrap().parse().unwrap();
            let body = decode_body(headers, body);
            (status, serde_json::from_str(&body).unwrap_or(Value::Null))
        })
        .await
        .unwrap()
    }

    /// 本用例触发的三段业务推理，按到达顺序；旁路调用被忽略。
    fn model_calls(&self) -> Vec<(Call, Value)> {
        self.calls
            .snapshot()
            .into_iter()
            .filter_map(|request| classify(&request).map(|call| (call, request)))
            .collect()
    }

    /// `GET /session/{id}/message` 的消息数组。
    async fn messages(&self, session: &str, query: &str) -> Vec<Value> {
        let (status, body) = self
            .get(&format!("/api/v2/session/{session}/message{query}"))
            .await;
        assert_eq!(status, 200, "the message endpoint answers: {body}");
        body["data"].as_array().cloned().unwrap_or_default()
    }

    /// 打开工作区的全局事件流：收尾断言用它确认这一轮以 `session.completed` 收场，
    /// 并且没有 `session.error`。
    async fn open_events(&self) -> BufReader<TcpStream> {
        let query: String =
            form_urlencoded::byte_serialize(self.work.to_string_lossy().as_bytes()).collect();
        let mut socket = TcpStream::connect(self.address).await.unwrap();
        let request = format!(
            "GET /api/v2/event?workspace={query} HTTP/1.1\r\nHost: {}\r\n\
             Authorization: Bearer {AUTH}\r\nAccept: text/event-stream\r\n\r\n",
            self.address
        );
        socket.write_all(request.as_bytes()).await.unwrap();
        let mut reader = BufReader::new(socket);
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        assert!(line.contains("200"), "the event stream opens: {line}");
        loop {
            line.clear();
            if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                panic!("the event stream closed before its headers ended");
            }
            if line == "\r\n" {
                break;
            }
        }
        reader
    }

    /// 在给定窗口内收集事件流的全部 `event`/`data` 帧。
    async fn collect_events(
        &self,
        reader: &mut BufReader<TcpStream>,
        window: Duration,
    ) -> Vec<(String, Value)> {
        let mut events = Vec::new();
        let _ = timeout(window, async {
            let mut event = String::new();
            let mut data: Vec<String> = Vec::new();
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                    break;
                }
                let line = line.trim_end_matches(['\r', '\n']).to_owned();
                if let Some(name) = line.strip_prefix("event: ") {
                    event = name.to_owned();
                } else if let Some(value) = line.strip_prefix("data: ") {
                    data.push(value.to_owned());
                }
                if line.is_empty() {
                    if !data.is_empty() {
                        let body = data.join("\n");
                        events.push((
                            event.clone(),
                            serde_json::from_str(&body).unwrap_or(Value::Null),
                        ));
                    }
                    event.clear();
                    data.clear();
                }
            }
        })
        .await;
        events
    }

    /// 停服务并收回等待中的任务；模型夹具在服务收场后一并取消。
    async fn shutdown(self) {
        self.stop.unwrap().send(()).unwrap();
        timeout(DEADLINE, self.server)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        self.model.abort();
    }
}

/// 一条消息里的全部文本片段。
fn text_parts(message: &Value) -> String {
    message["parts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|part| part["type"] == "text")
        .filter_map(|part| part["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

/// 递归收集目录下的 `.jsonl` 文件。
fn transcripts(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else if path.extension().is_some_and(|ext| ext == "jsonl") {
                found.push(path);
            }
        }
    }
    found
}

/// 递归结果里指定文件名的那个文件。
fn file_named(files: &[PathBuf], name: &str) -> Option<PathBuf> {
    files
        .iter()
        .find(|file| file.file_name().and_then(|value| value.to_str()) == Some(name))
        .cloned()
}

/// 路径里是否有某一级目录 / 文件名正好等于给定文本。
fn has_segment(path: &Path, segment: &str) -> bool {
    path.components()
        .any(|part| part.as_os_str() == std::ffi::OsStr::new(segment))
}

/// 装配与一次完整 Turn 的 future 在测试线程的默认栈上会溢出（本仓 `integration.rs` 里记过
/// 同类问题），所以在显式的大栈线程里跑一个单线程运行时。
#[test]
fn a_real_model_dispatches_a_subagent_and_the_result_returns_to_the_parent() {
    std::thread::Builder::new()
        .name("subagent-dispatch-blackbox".into())
        .stack_size(16 * 1024 * 1024)
        .spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("the test runtime is built")
                .block_on(dispatch_subagent())
        })
        .expect("the test thread is spawned")
        .join()
        .expect("the black-box test finishes");
}

async fn dispatch_subagent() {
    let running = start().await;
    running.create_parent().await;
    let mut events = running.open_events().await;
    running.prompt_and_wait().await;
    let seen = running
        .collect_events(&mut events, Duration::from_millis(500))
        .await;

    // 0. 这一轮以完成收场，没有运行期错误：模型侧的断言才代表真实链路。
    let names: Vec<&str> = seen.iter().map(|(name, _)| name.as_str()).collect();
    assert!(
        seen.iter().any(|(name, _)| name == "session.completed"),
        "the parent turn completes: {names:?}"
    );
    assert!(
        !seen.iter().any(|(name, _)| name == "session.error"),
        "the parent turn finishes without a run error: {seen:#?}"
    );

    // 1. 模型一侧：三段业务推理严格按「父 → 子 → 父」到达同一个回环模型。
    let calls = running.model_calls();
    let order: Vec<Call> = calls.iter().map(|(call, _)| *call).collect();
    assert_eq!(
        order,
        [
            Call::ParentPrompt,
            Call::ChildTask,
            Call::ParentContinuation
        ],
        "one parent turn with a sync subagent is exactly one parent prompt, one child task and one continuation: {calls:#?}"
    );
    let requests: Vec<&Value> = calls.iter().map(|(_, request)| request).collect();

    let tools: Vec<&str> = requests[0]["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|tool| tool["function"]["name"].as_str())
        .collect();
    assert!(
        tools.contains(&"Agent"),
        "the model must see the Agent tool: {tools:?}"
    );
    let first = text_parts_of_request(&requests[0]);
    assert!(
        first.contains(PROMPT),
        "the first request carries the user prompt: {first:?}"
    );

    let child_request = text_parts_of_request(&requests[1]);
    assert!(
        child_request.contains(CHILD_TASK),
        "the child request carries only the task prompt: {child_request:?}"
    );
    assert!(
        !child_request.contains(PROMPT),
        "the child request must not replay the parent prompt: {child_request:?}"
    );

    let last = last_message(&requests[2]).expect("the parent continuation has a last message");
    assert_eq!(
        last["role"], "tool",
        "the parent continuation is driven by the tool result: {last}"
    );
    assert!(
        last["content"]
            .as_str()
            .is_some_and(|content| content.ends_with(CHILD_REPLY)),
        "the tool result is the subagent's final reply: {last}"
    );

    // 2. 父会话消息接口：工具调用带同一调用标识，结果就是子代理正文，回合以父代理的答复收尾。
    //    显式带 `limit`：缺省查询走流式渲染，这里要的是契约的 `data` 数组。
    let parent_messages = running.messages(PARENT, "?limit=100").await;
    let parts: Vec<&Value> = parent_messages
        .iter()
        .flat_map(|message| message["parts"].as_array().into_iter().flatten())
        .collect();
    let call = parts
        .iter()
        .find(|part| part["type"] == "tool" && part["tool"] == "Agent")
        .unwrap_or_else(|| panic!("the parent session shows the Agent call: {parent_messages:#?}"));
    assert_eq!(
        call["callID"], CALL_ID,
        "the message view keeps the model's call id: {call}"
    );
    assert_eq!(
        call["state"]["status"], "completed",
        "the dispatched call completed: {call}"
    );
    assert!(
        call["state"]["output"]
            .as_str()
            .is_some_and(|output| output.ends_with(CHILD_REPLY)),
        "the message view exposes the subagent's reply: {call}"
    );
    let assistant_text = parent_messages
        .iter()
        .filter(|message| message["info"]["role"] == "assistant")
        .map(text_parts)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        assistant_text.contains(PARENT_REPLY),
        "the parent turn terminates with the model's answer: {assistant_text:?}"
    );

    // 3. 子代理会话：派发出来的子会话挂在父会话名下，消息接口按父会话断言可取。
    let (status, listed) = running.get("/api/v2/session?withSubSession=true").await;
    assert_eq!(status, 200, "the session list answers: {listed}");
    let child = listed
        .as_array()
        .into_iter()
        .flatten()
        .find(|item| item["parentID"] == PARENT && item["id"] != PARENT)
        .unwrap_or_else(|| panic!("the dispatched child session is listed: {listed}"));
    let child_id = child["id"]
        .as_str()
        .unwrap_or_else(|| panic!("the child session has an id: {child}"));
    let child_messages = running
        .messages(child_id, &format!("?limit=100&parentSessionId={PARENT}"))
        .await;
    let child_text = child_messages
        .iter()
        .map(text_parts)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        child_text.contains(CHILD_REPLY),
        "the child session records its own turn: {child_text:?}"
    );

    // 4. 磁盘：子代理转录落在父会话目录的 `subagents/` 下，子会话没有自己的主文件。
    let files = transcripts(running.data.path());
    let child_file = files
        .iter()
        .find(|file| {
            file.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("agent-") && name.ends_with(".jsonl"))
        })
        .unwrap_or_else(|| panic!("the subagent transcript is on disk: {files:?}"));
    assert!(
        has_segment(child_file, PARENT),
        "the subagent transcript lives under the parent session directory: {}",
        child_file.display()
    );
    assert!(
        has_segment(child_file, "subagents"),
        "the subagent transcript lives in the parent's subagents/ directory: {}",
        child_file.display()
    );
    let recorded = std::fs::read_to_string(child_file).unwrap();
    assert!(
        recorded.contains(CHILD_REPLY),
        "the child transcript contains the model's reply: {recorded}"
    );
    let parent_file = file_named(&files, &format!("{PARENT}.v2.jsonl"))
        .or_else(|| file_named(&files, &format!("{PARENT}.jsonl")));
    assert!(
        parent_file.is_some_and(|path| std::fs::read_to_string(path)
            .unwrap_or_default()
            .contains(PARENT_REPLY)),
        "the parent transcript records the final answer: {files:?}"
    );
    assert!(
        files.iter().all(|file| !file
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with(child_id))),
        "the subagent session does not get a main transcript of its own: {files:?}"
    );

    running.shutdown().await;
}

/// 解码 chunked 传输编码：`/message` 的分页/流式回答按块发送，最小 HTTP 客户端自己拆块。
fn decode_body(headers: &str, body: &str) -> String {
    let chunked = headers.lines().any(|line| {
        let lowered = line.to_ascii_lowercase();
        lowered.starts_with("transfer-encoding:") && lowered.contains("chunked")
    });
    if !chunked {
        return body.to_owned();
    }
    let mut decoded = String::new();
    let mut rest = body;
    while let Some((size_line, after)) = rest.split_once("\r\n") {
        let size = usize::from_str_radix(size_line.trim(), 16).unwrap_or(0);
        if size == 0 || after.len() < size {
            break;
        }
        let (chunk, after_chunk) = after.split_at(size);
        decoded.push_str(chunk);
        rest = after_chunk.strip_prefix("\r\n").unwrap_or(after_chunk);
    }
    decoded
}

/// 请求里每一条消息的文本片段，按消息顺序拼接。
fn text_parts_of_request(request: &Value) -> String {
    request["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|message| message["content"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}
