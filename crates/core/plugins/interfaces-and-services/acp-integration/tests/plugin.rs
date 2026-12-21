use codeagent_plugin_acp_integration::Factory;
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Runtime};
use core_runtime_services::acp::{
    AcpIntegrationService, AcpKernel, AcpKernelService, AcpTransport,
};
use futures_util::{
    future::BoxFuture,
    stream::{self, BoxStream},
};
use serde_json::{Value, json};
use std::{convert::Infallible, io, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    sync::{broadcast, mpsc},
    time::timeout,
};
struct Backend {
    calls: mpsc::UnboundedSender<(&'static str, Value)>,
    events: broadcast::Sender<Value>,
    /// Return an existing session for load/resume tests.
    resume: bool,
    mcp_sse: bool,
    fail_history_once: std::sync::atomic::AtomicBool,
    pause_abort: std::sync::atomic::AtomicBool,
}
impl AcpKernel for Backend {
    fn supports_image_prompts(&self) -> bool {
        true
    }
    fn supports_mcp_sse(&self) -> bool {
        self.mcp_sse
    }
    fn call(
        &self,
        operation: core_runtime_services::acp::AcpOperation,
        p: Value,
    ) -> BoxFuture<'_, io::Result<Value>> {
        Box::pin(async move {
            let op = operation.id();
            let rejected = p["permission_mode"] == "invalid"
                || p["selection"]["model"]["model_id"] == "invalid";
            if op == "session.messages"
                && self
                    .fail_history_once
                    .swap(false, std::sync::atomic::Ordering::Relaxed)
            {
                return Err(io::Error::other("history temporarily unavailable"));
            }
            if op == "session.messages" && self.resume {
                return Ok(
                    json!([{"info":{"id":"restored","role":"user"},"parts":[{"type":"text","text":"saved message"}]}]),
                );
            }
            if op == "session.messages" {
                return Ok(
                    json!({"data":[{"info":{"id":"current","role":"assistant"},"parts":[{"type":"text","text":"current reply"}]},{"info":{"id":"previous","role":"assistant"},"parts":[{"type":"text","text":"previous reply"}]}]}),
                );
            }
            let delay_abort = op == "session.abort"
                && self.events.receiver_count() > 0
                && self
                    .pause_abort
                    .swap(false, std::sync::atomic::Ordering::SeqCst);
            let delayed = p["requestID"] == "delayed";
            let queued =
                op == "session.prompt_async" && p["parts"][0]["text"] == "queue behind TUI";
            let started = op == "session.prompt_async" && p["parts"][0]["text"] == "recover";
            let mut release = self.events.subscribe();
            let slow_commands = op == "command.list" && p["directory"] == "/slow-project";
            self.calls.send((op, p)).unwrap();
            if slow_commands {
                while release.recv().await.unwrap() != "release commands" {}
                return Ok(json!([{"name":"stale-command"}]));
            }
            if queued {
                while release.recv().await.unwrap() != "queued receipt" {}
                return Ok(json!({"status":"queued","commandUuid":"later"}));
            }
            if started {
                return Ok(json!({"status":"started","prompt_id":"run-recover"}));
            }
            if delay_abort {
                while release.recv().await.unwrap() != "release abort" {}
            }
            if delayed {
                while release.recv().await.unwrap() != "release old reply" {}
                return Err(io::Error::other("old permission expired"));
            }
            if rejected {
                return Err(io::Error::other("kernel rejected configuration"));
            }
            Ok(match op {
                "session.list" => {
                    json!([{"id":"session1","directory":"/project","time":{"updated":1234.0}},{"id":"session2","directory":"/project","time":{"created":2000}},{"id":"unknown","directory":"/project"}])
                }
                "session.fork" if self.resume => json!({"id":"branch"}),
                "session.create" if self.resume => json!({"id":"fresh"}),
                "session.create" => json!({"id":"session1"}),
                "global.config.get" if self.resume => json!({"model":"global/model-a"}),
                "session.model.get" if self.resume => {
                    json!({"model_selection":{"provider_id":"chosen","model_id":"model-b"}})
                }
                "session.get" if self.resume => json!({"id":"session1","permission_mode":"plan"}),
                _ => Value::Null,
            })
        })
    }
    fn events(&self) -> BoxStream<'_, io::Result<Value>> {
        Box::pin(stream::unfold(
            self.events.subscribe(),
            |mut rx| async move {
                let value = rx.recv().await.ok()?;
                let event = if value.is_null() {
                    Err(io::Error::other("event transport failed"))
                } else {
                    Ok(value)
                };
                Some((event, rx))
            },
        ))
    }
}
struct Bind;
impl Plugin for Bind {
    type Config = Arc<Backend>;
    type Input = Arc<Backend>;
    type ApplyError = io::Error;
    type PrepareError = Infallible;
    fn name(&self) -> &str {
        "test.acp.kernel"
    }
    fn prepare(&self, c: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(c)
    }
    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(&self, ctx: PluginRunContext, k: &Self::Input) -> io::Result<()> {
        ctx.provide(Arc::new(AcpKernelService(k.clone())))
            .map_err(io::Error::other)?;
        Ok(())
    }
}
#[tokio::test]
async fn wire_prompt_waits_for_ide_permission_and_kernel_idle_then_retirement_aborts_session() {
    timeout(Duration::from_secs(5), exercise_connection())
        .await
        .unwrap();
}
async fn exercise_connection() {
    let rt = Runtime::new(tokio::runtime::Handle::current());
    let ctx = rt.context();
    let (calls, mut received) = mpsc::unbounded_channel();
    let events = broadcast::channel(16).0;
    let _provider = ctx
        .plugin(
            Bind,
            Arc::new(Backend {
                calls,
                events: events.clone(),
                pause_abort: true.into(),
                resume: false,
                mcp_sse: false,
                fail_history_once: false.into(),
            }),
        )
        .await
        .unwrap();
    let reference: Value =
        serde_json::from_str(include_str!("fixtures/typescript_session.json")).unwrap();
    let fiber = Factory.activate(&ctx, String::new()).await.unwrap();
    fiber.ready().await.unwrap();
    let endpoint = ctx
        .get::<AcpIntegrationService>()
        .unwrap()
        .call(|s, _| s.0.clone())
        .unwrap();
    let (client, server) = tokio::io::duplex(8192);
    let (input, output) = tokio::io::split(server);
    let serving =
        tokio::spawn(async move { endpoint.serve(AcpTransport::new(input, output)).await });
    let (reader, mut writer) = tokio::io::split(client);
    let mut lines = BufReader::new(reader).lines();
    macro_rules! send {
        ($f:expr) => {
            writer
                .write_all(format!("{}\n", $f).as_bytes())
                .await
                .unwrap()
        };
    }
    macro_rules! read {
        () => {
            serde_json::from_str::<Value>(&lines.next_line().await.unwrap().unwrap()).unwrap()
        };
    }
    send!(
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"clientCapabilities":{"elicitation":{"form":true}}}})
    );
    assert_eq!(read!()["result"], reference["initialize"]);
    send!(json!({"id":30,"method":"session/new","params":{"cwd":"/slow-project"}}));
    assert_eq!(read!()["result"]["sessionId"], "session1");
    while received.recv().await.unwrap().0 != "command.list" {}
    send!(json!({"id":31,"method":"session/close","params":{"sessionId":"session1"}}));
    assert_eq!(read!()["id"], 31);
    for method in ["session/load", "session/resume", "session/fork"] {
        send!(json!({"id":10,"method":method,"params":{"sessionId":"missing","cwd":"/project"}}));
        assert!(read!()["error"].is_object());
        while let Ok((op, _)) = received.try_recv() {
            assert_ne!(op, "session.create");
        }
    }
    send!(
        json!({"jsonrpc":"2.0","id":2,"method":"session/new","params":{"cwd":"/project","mcpServers":[{"type":"http","name":"remote","url":"http://localhost/mcp"},{"type":"sse","name":"unsupported","url":"http://localhost/sse"}]}})
    );
    assert_eq!(read!()["result"], reference["created"]);
    assert_eq!(read!()["params"]["update"], reference["commands"]);
    // The new session reuses the same ID. The old lookup must not publish to it.
    events.send(json!("release commands")).unwrap();
    let registered: Vec<_> = std::iter::from_fn(|| received.try_recv().ok())
        .filter(|(op, _)| *op == "mcp.add")
        .collect();
    assert_eq!(
        registered,
        vec![(
            "mcp.add",
            json!({"directory":"/project","mcpAddRequest":{"source":"config","name":"remote","config":{"type":"http","url":"http://localhost/mcp"},"persist":false,"sessionId":"session1"}})
        )]
    );
    send!(
        json!({"id":14,"method":"session/set_config_option","params":{"sessionId":"session1","configId":"obsolete","value":"x"}})
    );
    assert_eq!(read!()["error"]["code"], -32602);
    send!(
        json!({"id":15,"method":"session/prompt","params":{"sessionId":"session1","prompt":[{"type":"text","text":"read this"},{"type":"resource","resource":{"uri":"file:///doc.pdf","mimeType":"application/pdf","blob":"YQ=="}}]}})
    );
    assert_eq!(read!()["error"]["code"], -32602);
    assert!(received.try_recv().is_err());
    for (method, field) in [
        ("session/set_mode", "modeId"),
        ("session/set_model", "modelId"),
    ] {
        send!(json!({"id":11,"method":method,"params":{"sessionId":"session1",(field):"invalid"}}));
        assert_eq!(read!()["error"]["message"], "kernel rejected configuration");
    }
    send!(
        json!({"id":12,"method":"session/resume","params":{"sessionId":"session1","cwd":"/project"}})
    );
    let state = read!();
    assert_eq!(state["result"]["modes"], reference["created"]["modes"]);
    assert_eq!(state["result"]["models"], reference["created"]["models"]);
    assert_eq!(read!()["params"]["update"], reference["commands"]);
    for (method, params) in [
        ("session/set_model", json!({"modelId":"provider/org/model"})),
        (
            "session/set_config_option",
            json!({"configId":"model","value":"provider/org/model"}),
        ),
    ] {
        let mut params = params;
        params["sessionId"] = json!("session1");
        send!(json!({"id":13,"method":method,"params":params}));
        assert!(read!()["result"].is_object());
        loop {
            let (op, args) = received.recv().await.unwrap();
            assert_ne!(op, "global.config.update");
            if op == "session.model.select" && args["selection"]["model"]["model_id"] != "invalid" {
                assert_eq!(
                    args,
                    json!({"sessionID":"session1","selection":{"kind":"fixed","model":{"provider_id":"provider","model_id":"org/model"}}})
                );
                break;
            }
        }
    }
    send!(
        json!({"jsonrpc":"2.0","id":3,"method":"session/prompt","params":{"sessionId":"session1","prompt":[{"type":"text","text":"hello"},{"type":"resource","resource":{"uri":"file:///pic.png","mimeType":"image/png","blob":"YQ=="}}]}})
    );
    loop {
        let (op, args) = received.recv().await.unwrap();
        if op == "session.prompt_async" {
            assert_eq!(args["parts"][0]["text"], "hello");
            assert_eq!(args["parts"][1]["url"], "data:image/png;base64,YQ==");
            break;
        }
    }
    events.send(json!({"type":"permission.asked","properties":{"sessionID":"session1","id":"req","tool":{"callID":"call-42","messageID":"msg-1"},"permission":"Read"}})).unwrap();
    let req = loop {
        let f = read!();
        if f["method"] == "session/request_permission" {
            break f;
        }
    };
    assert_eq!(req["params"]["toolCall"]["toolCallId"], "call-42");
    send!(
        json!({"jsonrpc":"2.0","id":req["id"],"result":{"outcome":{"outcome":"selected","optionId":"allow"}}})
    );
    assert_eq!(
        received.recv().await.unwrap(),
        (
            "permission.reply",
            json!({"requestID":"req","reply":"once"})
        )
    );
    events.send(json!({"type":"permission.asked","properties":{"sessionID":"session1","id":"cancel-me","permission":"Read"}})).unwrap();
    let req = read!();
    assert_eq!(req["method"], "session/request_permission");
    assert_eq!(req["params"]["toolCall"]["toolCallId"], "cancel-me");
    send!(json!({"id":req["id"],"result":{"outcome":{"outcome":"cancelled"}}}));
    let (op, reply) = received.recv().await.unwrap();
    assert_eq!(op, "permission.reply");
    assert_eq!(reply["requestID"], "cancel-me");
    assert_eq!(reply["reply"], "reject");
    events.send(json!({"type":"question.asked","properties":{"sessionID":"session1","id":"q","questions":[{"header":"A B","question":"Choose one","options":[{"label":"A","description":"First"}]},{"header":"A B","question":"Choose several","multiSelect":true,"options":[]}]}})).unwrap();
    let form = read!();
    assert_eq!(form["method"], "elicitation/create");
    assert_eq!(
        form["params"]["requestedSchema"]["required"],
        json!(["a-b", "a-b-1"])
    );
    send!(
        json!({"jsonrpc":"2.0","id":form["id"],"result":{"action":"accept","content":{"a-b-1":["B","C"],"a-b":"A"}}})
    );
    assert_eq!(
        received.recv().await.unwrap(),
        (
            "question.reply",
            json!({"requestID":"q","answers":[["A"],["B","C"]]})
        )
    );
    events.send(json!({"type":"permission.asked","properties":{"sessionID":"session1","id":"delayed","permission":"Read"}})).unwrap();
    let req = read!();
    send!(json!({"id":req["id"],"result":{"outcome":{"outcome":"selected","optionId":"allow"}}}));
    assert_eq!(received.recv().await.unwrap().0, "permission.reply");
    let turn = &reference["turn"];
    for event in turn["events"].as_array().unwrap() {
        events.send(event.clone()).unwrap();
    }
    for expected in turn["updates"].as_array().unwrap() {
        assert_eq!(read!()["params"]["update"], *expected);
    }
    assert_eq!(read!()["result"], turn["response"]);
    send!(
        json!({"jsonrpc":"2.0","id":4,"method":"session/prompt","params":{"sessionId":"session1","prompt":[{"type":"image","data":"YQ==","mimeType":"image/png"}]}})
    );
    assert_eq!(
        read!()["result"],
        json!({"stopReason":"end_turn","_meta":{}})
    );
    assert!(received.try_recv().is_err());
    send!(
        json!({"id":41,"method":"session/prompt","params":{"sessionId":"session1","prompt":[
            {"type":"text","text":"/clear"},{"type":"image","data":"YQ==","mimeType":"image/png"}
        ]}})
    );
    let (op, args) = received.recv().await.unwrap();
    assert_eq!(op, "session.prompt_async");
    assert_eq!(args["parts"][0]["text"], "/clear");
    assert_eq!(args["parts"][1]["url"], "data:image/png;base64,YQ==");
    events.send(json!("release old reply")).unwrap();
    for (is_final, code) in [(false, "ApiError_001"), (true, "NewProviderError")] {
        events.send(json!({"type":"session.error","properties":{"sessionID":"session1","final":is_final,"error":{"message":code,"error_code":code}}})).unwrap();
        assert_eq!(
            read!()["params"]["update"]["content"]["text"],
            format!("[Session Error] {code}")
        );
    }
    // An older assistant reply in history and a delayed failure from the first turn
    // must produce neither an extra text chunk nor an abort in the second turn.
    assert_eq!(read!()["error"]["message"], "NewProviderError");
    send!(
        json!({"id":18,"method":"session/prompt","params":{"sessionId":"session1","prompt":[{"type":"text","text":"recover"}]}})
    );
    assert_eq!(received.recv().await.unwrap().0, "session.prompt_async");
    events.send(json!({"type":"session.completed","properties":{"sessionID":"session1","promptID":"old","reason":"failed"}})).unwrap();
    events.send(json!({"type":"message.created","properties":{"info":{"sessionID":"session1","role":"assistant","id":"current"}}})).unwrap();
    events.send(json!({"type":"session.updated","properties":{"sessionID":"session1","info":{"tokens":{"input":10.0,"output":5.0}}}})).unwrap();
    assert_eq!(read!()["params"]["update"]["used"], 15);
    events
        .send(json!({"type":"session.idle","properties":{"sessionID":"session1"}}))
        .unwrap();
    events.send(json!({"type":"session.completed","properties":{"sessionID":"session1","promptID":"run-recover","reason":"completed"}})).unwrap();
    assert_eq!(
        read!()["params"]["update"]["content"]["text"],
        "current reply"
    );
    let result = read!();
    assert_eq!(result["result"]["stopReason"], "end_turn");
    assert_eq!(result["result"]["usage"]["inputTokens"], 10);
    assert_eq!(result["result"]["usage"]["outputTokens"], 5);
    send!(
        json!({"id":4,"method":"session/prompt","params":{"sessionId":"session1","prompt":[{"type":"text","text":"next"}]}})
    );
    assert_eq!(received.recv().await.unwrap().0, "session.prompt_async");
    send!(
        json!({"jsonrpc":"2.0","id":5,"method":"session/prompt","params":{"sessionId":"session1","prompt":[{"type":"text","text":"two"}]}})
    );
    send!(json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":"session1"}}));
    assert_eq!(received.recv().await.unwrap().0, "session.abort");
    let mut returned = vec![];
    for _ in 0..2 {
        let frame = read!();
        assert_eq!(frame["result"]["stopReason"], "cancelled");
        returned.push(frame["id"].as_u64().unwrap());
    }
    returned.sort();
    assert_eq!(returned, vec![4, 5]);
    send!(
        json!({"id":20,"method":"session/prompt","params":{"sessionId":"session1","prompt":[{"type":"text","text":"waiting"}]}})
    );
    assert!(
        timeout(Duration::from_millis(30), received.recv())
            .await
            .is_err()
    );
    events.send(json!("release abort")).unwrap();
    assert_eq!(received.recv().await.unwrap().0, "session.prompt_async");
    events.send(json!({"type":"permission.asked","properties":{"sessionID":"session1","id":"disconnected","permission":"Read"}})).unwrap();
    let outstanding = read!();
    assert_eq!(outstanding["method"], "session/request_permission");
    events.send(Value::Null).unwrap();
    assert_eq!(received.recv().await.unwrap().0, "session.abort");
    assert_eq!(read!()["error"]["message"], "event transport failed");
    send!(
        json!({"id":21,"method":"session/prompt","params":{"sessionId":"session1","prompt":[{"type":"text","text":"later"}]}})
    );
    assert_eq!(read!()["error"]["message"], "event transport failed");
    while events.receiver_count() == 0 {
        tokio::task::yield_now().await;
    }
    send!(
        json!({"id":outstanding["id"],"result":{"outcome":{"outcome":"selected","optionId":"allow"}}})
    );
    send!(
        json!({"id":22,"method":"session/prompt","params":{"sessionId":"session1","prompt":[{"type":"text","text":"recover"}]}})
    );
    let (op, args) = received.recv().await.unwrap();
    assert_eq!(op, "session.prompt_async");
    assert_eq!(args["parts"][0]["text"], "recover");
    events.send(json!({"type":"session.completed","properties":{"sessionID":"session1","promptID":"run-recover","reason":"completed"}})).unwrap();
    let reply = read!();
    assert_eq!(reply["id"], 22);
    assert_eq!(reply["result"]["stopReason"], "end_turn");
    fiber.dispose().await.unwrap();
    serving.await.unwrap().unwrap();
    assert!(
        received.try_recv().is_err(),
        "retirement repeated an acknowledged abort"
    );
}

#[tokio::test]
async fn wire_jsonrpc_optional_terminal_output_raw_output_and_model_usage_size() {
    timeout(Duration::from_secs(5), exercise_details())
        .await
        .unwrap();
}

/// 对齐 TS 基准的行为细节：
/// - 帧不强制 `jsonrpc` 字段（初始化与权限应答均省略该字段）；
/// - 声明 `terminal_output` 能力后 tool_call_update 不附带 rawOutput；
/// - 未声明时 rawOutput 与 content 互斥回退；
/// - usage_update 的 size 取 modelUsage 匹配条目的 contextWindow，
///   且公共前缀同长时保留先出现的条目；
/// - TodoWrite 的 todos 非数组时 title 为 “Update TODOs”（无尾随冒号）。
async fn exercise_details() {
    let rt = Runtime::new(tokio::runtime::Handle::current());
    let ctx = rt.context();
    let (calls, mut received) = mpsc::unbounded_channel();
    let events = broadcast::channel(16).0;
    let _provider = ctx
        .plugin(
            Bind,
            Arc::new(Backend {
                calls,
                events: events.clone(),
                pause_abort: Default::default(),
                resume: false,
                mcp_sse: false,
                fail_history_once: false.into(),
            }),
        )
        .await
        .unwrap();
    let reference: Value =
        serde_json::from_str(include_str!("fixtures/typescript_session.json")).unwrap();
    let fiber = Factory.activate(&ctx, String::new()).await.unwrap();
    fiber.ready().await.unwrap();
    let endpoint = ctx
        .get::<AcpIntegrationService>()
        .unwrap()
        .call(|s, _| s.0.clone())
        .unwrap();
    let (client, server) = tokio::io::duplex(8192);
    let (input, output) = tokio::io::split(server);
    let serving =
        tokio::spawn(async move { endpoint.serve(AcpTransport::new(input, output)).await });
    let (reader, mut writer) = tokio::io::split(client);
    let mut lines = BufReader::new(reader).lines();
    macro_rules! send {
        ($f:expr) => {
            writer
                .write_all(format!("{}\n", $f).as_bytes())
                .await
                .unwrap()
        };
    }
    macro_rules! read {
        () => {
            serde_json::from_str::<Value>(&lines.next_line().await.unwrap().unwrap()).unwrap()
        };
    }
    macro_rules! emit {
        ($e:expr) => {
            events.send($e).unwrap()
        };
    }

    // M3：省略 jsonrpc 字段，initialize 仍按 method 分发。
    send!(
        json!({"id":1,"method":"initialize","params":{"clientCapabilities":{"_meta":{"terminal_output":true}}}})
    );
    assert_eq!(read!()["result"], reference["initialize"]);
    send!(json!({"id":2,"method":"session/new","params":{"cwd":"/project"}}));
    assert_eq!(read!()["result"], reference["created"]);
    assert_eq!(read!()["params"]["update"], reference["commands"]);
    send!(
        json!({"id":3,"method":"session/prompt","params":{"sessionId":"session1","prompt":[{"type":"text","text":"hi"}]}})
    );
    // session/new 的 snapshot（config.providers 等）先入队，等到本 turn 的 prompt_async。
    loop {
        let (op, _) = received.recv().await.unwrap();
        if op == "session.prompt_async" {
            break;
        }
    }

    emit!(json!({"type":"question.asked","properties":{"sessionID":"other","id":"foreign"}}));
    emit!(
        json!({"type":"question.asked","properties":{"sessionID":"session1","id":"unsupported","questions":[{"header":"choice"}]}})
    );
    assert_eq!(
        received.recv().await.unwrap(),
        ("question.reject", json!({"requestID":"unsupported"}))
    );
    emit!(
        json!({"type":"message.part.delta","properties":{"sessionID":"session1","field":"text","delta":"hi"}})
    );
    assert_eq!(
        read!()["params"]["update"],
        json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"hi"}})
    );
    emit!(
        json!({"type":"message.part.updated","properties":{"sessionID":"session1","part":{"type":"tool","callID":"e1","tool":"Edit","state":{"status":"running","input":{"file_path":"/project/a.rs"}}}}})
    );
    assert_eq!(
        read!()["params"]["update"],
        json!({"sessionUpdate":"tool_call","toolCallId":"e1","title":"Edit a.rs","kind":"edit","status":"pending","rawInput":{"file_path":"/project/a.rs"},"_meta":{"codeAgentCLI":{"toolName":"Edit"}}})
    );
    emit!(
        json!({"type":"message.part.updated","properties":{"sessionID":"session1","part":{"type":"tool","callID":"e1","tool":"Edit","state":{"status":"completed","output":"applied"}}}})
    );
    // M2：声明 terminal_output 后，Edit 的空 content 不回退 rawOutput。
    assert_eq!(
        read!()["params"]["update"],
        json!({"sessionUpdate":"tool_call_update","toolCallId":"e1","title":"Edit a.rs","status":"completed","_meta":{"codeAgentCLI":{"toolName":"Edit"}}})
    );
    for state in [
        json!({"status":"running","input":{}}),
        json!({"status":"error","error":"file is locked"}),
    ] {
        emit!(
            json!({"type":"message.part.updated","properties":{"sessionID":"session1","part":{"type":"tool","callID":"failed-edit","tool":"Edit","state":state}}})
        );
        let frame = read!();
        if state["status"] == "error" {
            let update = &frame["params"]["update"];
            assert_eq!(update["status"], "failed");
            assert!(
                update["content"][0]["content"]["text"]
                    .as_str()
                    .unwrap()
                    .contains("file is locked")
            );
        }
    }
    emit!(
        json!({"type":"message.created","properties":{"sessionID":"session1","info":{"role":"assistant","modelID":"zai/glm-4"}}})
    );

    // M6/M7：modelUsage 两个条目与 assistant 模型的公共前缀同长（9），
    // 先出现的 zai/glm-4（contextWindow 100）胜出，而非 zai/glm-4a（999）；
    // usage_update 的 size 用该动态值而不是 200000 默认。
    emit!(
        json!({"type":"message.created","properties":{"sessionID":"session1","info":{"role":"result","subtype":"success","usage":{"input_tokens":2,"output_tokens":3},"modelUsage":{"zai/glm-4":{"contextWindow":100},"zai/glm-4a":{"contextWindow":999}},"total_cost_usd":0.5}}})
    );
    assert_eq!(
        read!()["params"]["update"],
        json!({"sessionUpdate":"usage_update","used":5,"size":100,"cost":{"amount":0.5,"currency":"USD"}})
    );
    emit!(json!({"type":"session.idle","properties":{"sessionID":"session1"}}));
    let done = read!();
    assert_eq!(done["result"]["stopReason"], "end_turn");
    assert_eq!(
        done["result"]["usage"],
        json!({"inputTokens":2,"outputTokens":3,"cachedReadTokens":0,"cachedWriteTokens":0,"totalTokens":5})
    );

    // 重新 initialize 且不声明 terminal_output：rawOutput 回归。
    send!(
        json!({"id":4,"method":"initialize","params":{"clientCapabilities":{"elicitation":{"form":true}}}})
    );
    assert_eq!(read!()["result"], reference["initialize"]);
    send!(
        json!({"id":5,"method":"session/prompt","params":{"sessionId":"session1","prompt":[{"type":"text","text":"again"}]}})
    );
    loop {
        let (op, _) = received.recv().await.unwrap();
        if op == "session.prompt_async" {
            break;
        }
    }
    emit!(
        json!({"type":"message.part.delta","properties":{"sessionID":"session1","field":"text","delta":"again"}})
    );
    let _ = read!();
    emit!(
        json!({"type":"message.part.updated","properties":{"sessionID":"session1","part":{"type":"tool","callID":"e2","tool":"Edit","state":{"status":"running","input":{"file_path":"/project/a.rs"}}}}})
    );
    let _ = read!();
    emit!(
        json!({"type":"message.part.updated","properties":{"sessionID":"session1","part":{"type":"tool","callID":"e2","tool":"Edit","state":{"status":"completed","output":"applied twice"}}}})
    );
    assert_eq!(
        read!()["params"]["update"],
        json!({"sessionUpdate":"tool_call_update","toolCallId":"e2","title":"Edit a.rs","status":"completed","rawOutput":"applied twice","_meta":{"codeAgentCLI":{"toolName":"Edit"}}})
    );

    // M8：todos 非数组时 TodoWrite 的权限请求标题为 “Update TODOs”。
    emit!(
        json!({"type":"permission.asked","properties":{"sessionID":"session1","id":"r2","permission":"TodoWrite","metadata":{"input":{"todos":"oops"}}}})
    );
    let request = read!();
    assert_eq!(request["method"], "session/request_permission");
    assert_eq!(
        request["params"]["toolCall"],
        json!({"toolCallId":"r2","title":"Update TODOs","kind":"think","status":"pending","rawInput":{"todos":"oops"}})
    );
    assert_eq!(
        request["params"]["options"],
        json!([{"kind":"allow_once","name":"Allow","optionId":"allow"},{"kind":"reject_once","name":"Reject","optionId":"reject"}])
    );
    send!(
        json!({"id":request["id"],"result":{"outcome":{"outcome":"selected","optionId":"allow_always"}}})
    );
    assert_eq!(
        received.recv().await.unwrap(),
        (
            "permission.reply",
            json!({"requestID":"r2","reply":"reject","message":"Permission denied by client"})
        )
    );
    emit!(json!({"type":"session.idle","properties":{"sessionID":"session1"}}));
    assert_eq!(read!()["result"]["stopReason"], "end_turn");
    // The IDE now only observes this session. A second client starts work.
    emit!(
        json!({"type":"permission.asked","properties":{"sessionID":"session1","id":"foreign-permission"}})
    );
    emit!(
        json!({"type":"question.asked","properties":{"sessionID":"session1","id":"foreign-question","questions":[{"header":"choice"}]}})
    );
    // This notification is delivered even while idle, so it fences the preceding events.
    emit!(
        json!({"type":"permission.mode_changed","properties":{"sessionID":"session1","mode":"plan"}})
    );
    assert_eq!(
        read!()["params"]["update"]["sessionUpdate"],
        "current_mode_update"
    );
    assert_eq!(
        read!()["params"]["update"]["sessionUpdate"],
        "config_option_update"
    );
    send!(json!({"id":9,"method":"session/cancel","params":{"sessionId":"session1"}}));
    assert_eq!(read!()["id"], 9);
    send!(
        json!({"id":10,"method":"session/prompt","params":{"sessionId":"session1","prompt":[{"type":"text","text":"queue behind TUI"}]}})
    );
    assert_eq!(received.recv().await.unwrap().0, "session.prompt_async");
    emit!(
        json!({"type":"permission.asked","properties":{"sessionID":"session1","id":"belongs-to-tui"}})
    );
    emit!(json!({"type":"session.idle","properties":{"sessionID":"session1"}}));
    emit!(json!("queued receipt"));
    let completed = read!();
    assert_eq!(completed["id"], 10);
    assert_eq!(
        completed["result"],
        json!({"stopReason":"end_turn","_meta":{}})
    );
    fiber.dispose().await.unwrap();
    serving.await.unwrap().unwrap();
    assert!(
        received.try_recv().is_err(),
        "an idle IDE sent a decision or aborted another client’s run"
    );
}

#[tokio::test]
async fn wire_restore_registers_only_structurally_supported_mcp_servers() {
    timeout(Duration::from_secs(5), exercise_mcp_restore())
        .await
        .unwrap();
}

/// M5：restore（session.get 命中）路径下 mcp.add 只注册结构可识别的 server：
/// stdio 须带 command，HTTP 须带 url；
/// 其余传输不注册。
async fn exercise_mcp_restore() {
    let rt = Runtime::new(tokio::runtime::Handle::current());
    let ctx = rt.context();
    let (calls, mut received) = mpsc::unbounded_channel();
    let events = broadcast::channel(16).0;
    let _provider = ctx
        .plugin(
            Bind,
            Arc::new(Backend {
                calls,
                events: events.clone(),
                pause_abort: Default::default(),
                resume: true,
                mcp_sse: true,
                fail_history_once: true.into(),
            }),
        )
        .await
        .unwrap();
    let mut reference: Value =
        serde_json::from_str(include_str!("fixtures/typescript_session.json")).unwrap();
    let fiber = Factory.activate(&ctx, String::new()).await.unwrap();
    fiber.ready().await.unwrap();
    let endpoint = ctx
        .get::<AcpIntegrationService>()
        .unwrap()
        .call(|s, _| s.0.clone())
        .unwrap();
    let (client, server) = tokio::io::duplex(8192);
    let (input, output) = tokio::io::split(server);
    let serving =
        tokio::spawn(async move { endpoint.serve(AcpTransport::new(input, output)).await });
    let (reader, mut writer) = tokio::io::split(client);
    let mut lines = BufReader::new(reader).lines();
    macro_rules! send {
        ($f:expr) => {
            writer
                .write_all(format!("{}\n", $f).as_bytes())
                .await
                .unwrap()
        };
    }
    macro_rules! read {
        () => {
            serde_json::from_str::<Value>(&lines.next_line().await.unwrap().unwrap()).unwrap()
        };
    }
    send!(json!({"id":1,"method":"initialize","params":{"clientCapabilities":{}}}));
    reference["initialize"]["agentCapabilities"]["mcpCapabilities"]["sse"] = json!(true);
    assert_eq!(read!()["result"], reference["initialize"]);
    send!(
        json!({"id":10,"method":"session/load","params":{"sessionId":"session1","cwd":"/project"}})
    );
    assert_eq!(
        read!()["error"]["message"],
        "history temporarily unavailable"
    );
    send!(
        json!({"id":11,"method":"session/set_mode","params":{"sessionId":"session1","modeId":"plan"}})
    );
    assert_eq!(read!()["error"]["message"], "Session not found");
    // session/load（session.get 命中已有内核会话）走 restore 路径，即 TS 的
    // registerMcpServers 等价层：mcp.add 逐个注册 ACP 传入的 mcpServers。
    send!(
        json!({"id":2,"method":"session/load","params":{"sessionId":"session1","cwd":"/project","mcpServers":[
            {"name":"stdio-ok","command":"node","args":["s.js"]},
            {"name":"sse-ok","type":"sse","url":"https://example.test/events","headers":[{"name":"Accept","value":"text/event-stream"}]},
            {"name":"ws-bad","type":"ws","url":"wss://x"},
        ]}})
    );
    assert_eq!(
        read!()["params"]["update"]["content"]["text"],
        "saved message"
    );
    let loaded = read!();
    assert!(
        loaded["result"].is_object(),
        "session/load 应返回会话状态: {loaded}"
    );
    assert_eq!(loaded["result"]["modes"]["currentModeId"], "plan");
    assert_eq!(loaded["result"]["configOptions"][0]["currentValue"], "plan");
    assert_eq!(
        loaded["result"]["models"]["currentModelId"],
        "chosen/model-b"
    );
    assert_eq!(
        loaded["result"]["configOptions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|o| o["id"] == "model")
            .unwrap()["currentValue"],
        "chosen/model-b"
    );
    let _commands = read!();
    let mut added = vec![];
    while let Ok((op, args)) = received.try_recv() {
        if op == "mcp.add" {
            added.push(args);
        }
    }
    added.sort_by_key(|request| {
        request["mcpAddRequest"]["name"]
            .as_str()
            .unwrap()
            .to_owned()
    });
    assert_eq!(
        added,
        vec![
            json!({"directory":"/project","mcpAddRequest":{"source":"config","name":"sse-ok","config":{"type":"sse","url":"https://example.test/events","headers":{"Accept":"text/event-stream"}},"persist":false,"sessionId":"session1"}}),
            json!({"directory":"/project","mcpAddRequest":{"source":"config","name":"stdio-ok","config":{"type":"stdio","command":"node","args":["s.js"]},"persist":false,"sessionId":"session1"}})
        ]
    );
    for id in [3, 5] {
        send!(json!({"id":id,"method":"session/list","params":{"cwd":"/project"}}));
        assert_eq!(received.recv().await.unwrap().0, "session.list");
        let response = read!();
        let listed = &response["result"]["sessions"];
        assert_eq!(listed[0]["updatedAt"], "1970-01-01T00:00:01.234Z");
        assert_eq!(listed[1]["updatedAt"], "1970-01-01T00:00:02.000Z");
        let fallback = listed[2]["updatedAt"].as_str().unwrap();
        assert_eq!(fallback.len(), 24);
        assert!(fallback.starts_with(&time::OffsetDateTime::now_utc().year().to_string()));
        assert!(fallback.ends_with('Z'));
    }
    for (command, operation, created) in [
        ("/fork", "session.fork", "branch"),
        ("/clear", "session.create", "fresh"),
    ] {
        send!(
            json!({"id":20,"method":"session/prompt","params":{"sessionId":"session1",
            "prompt":[{"type":"text","text":command}]}})
        );
        let notice = read!();
        assert_eq!(notice["params"]["sessionId"], "session1");
        assert_eq!(
            notice["params"]["update"]["content"]["text"],
            format!("Created session {created}")
        );
        let result = read!();
        assert_eq!(
            result["result"]["_meta"]["codeAgentCLI"]["sessionId"],
            created
        );
        let calls: Vec<_> = std::iter::from_fn(|| received.try_recv().ok()).collect();
        assert!(calls.iter().all(|(op, _)| *op != "session.prompt_async"));
        let (_, args) = calls.iter().find(|(op, _)| *op == operation).unwrap();
        assert_eq!(args["directory"], "/project");
        if command == "/fork" {
            assert_eq!(args["sessionID"], "session1");
        } else {
            assert_eq!(args["permission_mode"], "plan");
        }
        send!(
            json!({"id":21,"method":"session/resume","params":{"sessionId":created,"cwd":"/project"}})
        );
        assert_eq!(read!()["result"]["modes"]["currentModeId"], "plan");
        assert_eq!(read!()["params"]["sessionId"], created);
        while let Ok((op, _)) = received.try_recv() {
            assert_ne!(op, "session.get");
        }
    }
    send!(
        json!({"id":4,"method":"session/prompt","params":{"sessionId":"session1","prompt":[{"type":"text","text":"no idle event"}]}})
    );
    let (op, args) = received.recv().await.unwrap();
    assert_eq!(op, "session.prompt_async");
    assert_eq!(
        args["model"],
        json!({"providerID":"chosen","modelID":"model-b"})
    );
    writer.shutdown().await.unwrap();
    assert_eq!(read!()["result"]["stopReason"], "cancelled");
    serving.await.unwrap().unwrap();
    let endpoint = ctx
        .get::<AcpIntegrationService>()
        .unwrap()
        .call(|service, _| service.0.clone())
        .unwrap();
    let (output, editor) = tokio::io::duplex(512);
    drop(editor);
    let initialize = b"{\"id\":1,\"method\":\"initialize\",\"params\":{}}\n";
    endpoint
        .serve(AcpTransport::new(&initialize[..], output))
        .await
        .unwrap();
    fiber.dispose().await.unwrap();
    assert_eq!(
        received.recv().await.unwrap(),
        ("session.abort", json!({"sessionID":"session1"}))
    );
}
