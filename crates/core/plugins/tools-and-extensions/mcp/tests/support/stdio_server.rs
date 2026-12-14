//! 测试用的最小 MCP 服务器和启动它的启动器。
//!
//! 服务器就是测试程序本身：带上环境变量重新运行本程序里名为
//! [`stdio_server_helper`] 的测试，它就读取标准输入上的 JSON-RPC 请求，把结果写到
//! 标准输出。这样集成测试不需要额外的可执行文件。
//!
//! 本模块由多个测试程序共用，每个程序只用到其中一部分。

// 共享的辅助模块：各个测试程序只使用其中一部分。
#![allow(dead_code)]

use mcp_contracts::{
    McpStdioCommand, McpStdioLaunchError, McpStdioLaunchFuture, McpStdioLauncher, McpStdioPipes,
    McpStdioProcess,
};
use serde_json::{Value, json};
use std::future::Future;
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::pin::Pin;
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Child;

/// 带上这个环境变量时，测试程序充当服务器。
pub const SERVER_ENV: &str = "CODEAGENT_MCP_TEST_SERVER";
/// 带上这个环境变量时，服务器另外声明 `resources` 能力。
pub const RESOURCES_ENV: &str = "CODEAGENT_MCP_TEST_RESOURCES";
/// 带上这个环境变量时，服务器另外提供工具 `ask`，它在执行时向用户发起问询。
pub const ELICIT_ENV: &str = "CODEAGENT_MCP_TEST_ELICIT";
/// 充当服务器的测试在本测试程序里的名字。
pub const SERVER_TEST: &str = "support::stdio_server::stdio_server_helper";
/// 服务器发起问询时使用的请求编号。
const ELICITATION_REQUEST_ID: &str = "ask-1";

/// 测试用的启动器：直接启动配置里给出的程序。生产环境由宿主提供启动器，并按
/// 工具共用的规则解析命令；测试里的命令都是测试程序的绝对路径。
pub struct TestLauncher;

impl McpStdioLauncher for TestLauncher {
    fn launch(&self, command: &McpStdioCommand) -> McpStdioLaunchFuture<'_> {
        let program = command.command.clone();
        let args = command.args.clone();
        let env = command.env.clone();
        let directory = command.directory.clone();
        Box::pin(async move {
            let mut process = tokio::process::Command::new(&program);
            process
                .args(&args)
                .envs(&env)
                .current_dir(&directory)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            let child = process.spawn().map_err(|error| McpStdioLaunchError {
                message: format!("the server process cannot be started ({:?})", error.kind()),
            })?;
            Ok(Box::new(TestProcess { child: Some(child) }) as Box<dyn McpStdioProcess>)
        })
    }
}

struct TestProcess {
    child: Option<Child>,
}

impl McpStdioProcess for TestProcess {
    fn take_pipes(&mut self) -> Option<McpStdioPipes> {
        let child = self.child.as_mut()?;
        Some(McpStdioPipes {
            stdin: Box::pin(child.stdin.take()?),
            stdout: Box::pin(child.stdout.take()?),
            stderr: child.stderr.take().map(|stderr| Box::pin(stderr) as _),
        })
    }

    fn shutdown(&mut self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        let Some(mut child) = self.child.take() else {
            return Box::pin(async {});
        };
        Box::pin(async move {
            drop(child.stdin.take());
            if tokio::time::timeout(Duration::from_secs(3), child.wait())
                .await
                .is_err()
            {
                let _unused = child.kill().await;
            }
        })
    }
}

/// 服务器提供的工具。`fail` 和 `broken_schema` 的参数定义带有工具运行时不支持的
/// 写法，用来确认登记前做了投影。
#[must_use]
pub fn tools() -> Value {
    json!([
        {
            "name": "echo",
            "description": "Repeat the text back",
            "inputSchema": {
                "type": "object",
                "properties": { "text": { "type": "string", "default": "hello", "minLength": 1 } },
                "required": ["text"]
            },
            "annotations": { "readOnlyHint": true }
        },
        {
            "name": "fail",
            "description": "Always reports an error",
            "inputSchema": { "type": "object", "anyOf": [{ "minimum": 1 }] }
        },
        {
            "name": "broken_schema",
            "description": "Its definition uses keywords the runtime rejects",
            "inputSchema": { "type": "object", "properties": { "n": { "type": "integer", "minimum": 1, "maximum": 5 } } }
        }
    ])
}

/// 启动这台服务器所需的命令和参数。
///
/// # Panics
///
/// 当前测试程序的位置无法取得时 panic，这只在测试环境损坏时发生。
#[must_use]
pub fn server_command() -> (String, Vec<String>) {
    let executable: PathBuf = std::env::current_exe().expect("the test program has a location");
    (
        executable.to_string_lossy().into_owned(),
        vec![
            "--exact".to_owned(),
            SERVER_TEST.to_owned(),
            "--nocapture".to_owned(),
        ],
    )
}

/// 一台指向本服务器的 stdio 配置。
///
/// # Panics
///
/// 同 [`server_command`]。
#[must_use]
pub fn server_config() -> Value {
    let (command, args) = server_command();
    json!({ "type": "stdio", "command": command, "args": args, "env": { SERVER_ENV: "1" } })
}

/// 一台另外提供资源的 stdio 配置。
///
/// # Panics
///
/// 同 [`server_command`]。
#[must_use]
pub fn resource_server_config() -> Value {
    let (command, args) = server_command();
    json!({
        "type": "stdio",
        "command": command,
        "args": args,
        "env": { SERVER_ENV: "1", RESOURCES_ENV: "1" }
    })
}

/// 一台另外提供资源、并且会向用户发起问询的 stdio 配置。
///
/// # Panics
///
/// 同 [`server_command`]。
#[must_use]
pub fn elicitation_server_config() -> Value {
    let (command, args) = server_command();
    json!({
        "type": "stdio",
        "command": command,
        "args": args,
        "env": { SERVER_ENV: "1", ELICIT_ENV: "1" }
    })
}

/// 服务器发起问询时向用户提出的表单。
#[must_use]
pub fn elicitation_form() -> Value {
    json!({
        "type": "object",
        "properties": { "city": { "type": "string" } },
        "required": ["city"]
    })
}

/// 服务器在执行工具时发起的那条问询。
#[must_use]
pub fn elicitation_request() -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": ELICITATION_REQUEST_ID,
        "method": "elicitation/create",
        "params": { "message": "Which city?", "requestedSchema": elicitation_form() }
    })
}

/// 把用户对问询的答复写成工具结果。
#[must_use]
pub fn elicitation_result(answer: &Value) -> Value {
    let text = match answer["action"].as_str().unwrap_or_default() {
        "accept" => format!(
            "city: {}",
            answer["content"]["city"].as_str().unwrap_or_default()
        ),
        "decline" => "declined".to_owned(),
        _ => "cancelled".to_owned(),
    };
    json!({ "content": [{ "type": "text", "text": text }] })
}

/// 服务器提供的资源。
#[must_use]
pub fn resources() -> Value {
    json!([
        { "uri": "mem://notes", "name": "notes", "mimeType": "text/plain", "description": "Short notes" },
        { "uri": "mem://pixel", "name": "pixel", "mimeType": "image/png" }
    ])
}

/// 读取一项资源。文本和 base64 二进制各一种，其余地址报告为不存在。
fn read_resource(params: &Value) -> Result<Value, Value> {
    match params["uri"].as_str().unwrap_or_default() {
        "mem://notes" => Ok(json!({ "contents": [
            { "uri": "mem://notes", "mimeType": "text/plain", "text": "hello from the server" }
        ] })),
        "mem://pixel" => Ok(json!({ "contents": [
            { "uri": "mem://pixel", "mimeType": "image/png", "blob": "iVBORw0KGgo=" }
        ] })),
        other => Err(json!({ "code": -32002, "message": format!("no resource {other}") })),
    }
}

/// 平时是一个空测试；带上环境变量时充当服务器，直到标准输入关闭。
#[test]
fn stdio_server_helper() {
    if std::env::var_os(SERVER_ENV).is_some() {
        serve();
    }
}

fn serve() {
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    let with_resources = std::env::var_os(RESOURCES_ENV).is_some();
    let with_elicitation = std::env::var_os(ELICIT_ENV).is_some();
    // 等待用户答复的那次工具调用；答复到达后用它写回工具结果。
    let mut asking: Option<Value> = None;
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let Ok(request) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        // 客户端对问询的答复：用户填写的内容成为这次工具调用的结果。
        if asking
            .as_ref()
            .is_some_and(|_| request["id"] == ELICITATION_REQUEST_ID)
        {
            let call = asking.take().expect("a tool call is waiting");
            let response = json!({
                "jsonrpc": "2.0",
                "id": call["id"],
                "result": elicitation_result(&request["result"])
            });
            if writeln!(stdout, "{response}").is_err() || stdout.flush().is_err() {
                break;
            }
            continue;
        }
        let Some(method) = request.get("method").and_then(Value::as_str) else {
            continue;
        };
        let capabilities = if with_resources {
            json!({ "tools": {}, "resources": {} })
        } else {
            json!({ "tools": {} })
        };
        let result = match method {
            "initialize" => json!({
                "protocolVersion": request["params"]["protocolVersion"],
                "capabilities": capabilities,
                "serverInfo": { "name": "test-server", "version": "0.0.0" }
            }),
            "tools/list" => {
                let mut listed = tools().as_array().expect("tools are a list").clone();
                if with_elicitation {
                    listed.push(json!({
                        "name": "ask",
                        "description": "Asks the user for a city",
                        "inputSchema": { "type": "object" }
                    }));
                }
                json!({ "tools": listed })
            }
            // 工具在执行中向用户发起问询，答复到达之前不返回结果。
            "tools/call" if with_elicitation && request["params"]["name"] == "ask" => {
                asking = Some(request.clone());
                let question = elicitation_request();
                if writeln!(stdout, "{question}").is_err() || stdout.flush().is_err() {
                    break;
                }
                continue;
            }
            "tools/call" => call(&request["params"]),
            "resources/list" => json!({ "resources": resources() }),
            "resources/read" => match read_resource(&request["params"]) {
                Ok(result) => result,
                Err(error) => {
                    let response = json!({ "jsonrpc": "2.0", "id": request["id"], "error": error });
                    if writeln!(stdout, "{response}").is_err() || stdout.flush().is_err() {
                        break;
                    }
                    continue;
                }
            },
            _ => continue,
        };
        let response = json!({ "jsonrpc": "2.0", "id": request["id"], "result": result });
        if writeln!(stdout, "{response}").is_err() || stdout.flush().is_err() {
            break;
        }
    }
}

fn call(params: &Value) -> Value {
    let text = params["arguments"]["text"].as_str().unwrap_or_default();
    match params["name"].as_str().unwrap_or_default() {
        "echo" => {
            // 文本以 "sleep:" 开头时，先等待指定的毫秒数再回应，用来验证调用超时。
            if let Some(millis) = text
                .strip_prefix("sleep:")
                .and_then(|rest| rest.parse().ok())
            {
                std::thread::sleep(std::time::Duration::from_millis(millis));
            }
            json!({
                "content": [{ "type": "text", "text": format!("echo: {text}") }]
            })
        }
        "fail" => {
            json!({ "content": [{ "type": "text", "text": "the tool refuses to run" }], "isError": true })
        }
        other => json!({
            "content": [{ "type": "text", "text": format!("unknown tool {other}") }],
            "isError": true
        }),
    }
}
