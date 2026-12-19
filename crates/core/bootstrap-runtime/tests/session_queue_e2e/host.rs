//! 临时工作区、回环模型与真实 HTTP 服务。
use axum::{Json, Router, routing::post};
use codeagent_plugin_model_providers::LoopbackModelProvider;
use core_bootstrap_runtime::LocalService;
use core_wire::responses::prompt::{AcceptedPromptResponse, AcceptedPromptResponseStatus};
use serde_json::{Value, json};
use std::{net::SocketAddr, time::Duration};
use tokio::{
    net::TcpListener,
    sync::{mpsc, oneshot},
    task::JoinHandle,
    time::timeout,
};

#[path = "prompt_support.rs"]
mod prompt_support;
#[path = "transport.rs"]
mod transport;
use transport::{Events, send};
const LIMIT: Duration = Duration::from_secs(25);

/// 宿主回环插件发布的固定模型，登记意图与实际调用使用同一组参数。
pub fn model() -> Value {
    json!({"providerID":"codeagent.provider.loopback-text","modelID":"model-a"})
}

/// 每次模型调用要由测试显式放行，避免依赖 sleep 推断先后顺序。
pub struct Host {
    /// 供权限回归限定工具目标，只允许访问本用例的临时工作区。
    workspace: std::path::PathBuf,
    /// 本次服务的独立端口。
    address: SocketAddr,
    /// 通过创建回执获得的会话标识。
    sid: String,
    /// 订阅完成后才允许提交输入。
    events: Events,
    /// 模型请求及其单次应答许可。
    calls: mpsc::UnboundedReceiver<(Value, oneshot::Sender<Option<Value>>)>,
    /// 停止接收 HTTP 调用。
    stop: oneshot::Sender<()>,
    /// 确保宿主排空后再销毁测试目录。
    server: JoinHandle<std::io::Result<()>>,
    /// 仅本地可达的模型替身。
    model: JoinHandle<()>,
}

impl Host {
    /// 使用宿主线程栈；等运行时关闭数据库句柄后再回收临时目录。
    pub fn run(test: impl AsyncFnOnce(Self)) -> std::io::Result<()> {
        let directory = tempfile::tempdir()?;
        core_bootstrap_runtime::host::run(async {
            test(Self::start(directory.path()).await).await;
            Ok(())
        })
    }

    /// 使用生产默认 V2 路径，唯一替换的外部依赖是模型。
    async fn start(directory: &std::path::Path) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream = listener.local_addr().unwrap();
        let (tx, calls) = mpsc::unbounded_channel();
        let router = Router::new().route(
            "/v1/chat/completions",
            post(move |Json(body): Json<Value>| {
                let tx = tx.clone();
                async move {
                    let (release, wait) = oneshot::channel::<Option<Value>>();
                    tx.send((body, release)).unwrap();
                    let choice = wait.await.unwrap_or_default().unwrap_or_else(|| {
                    json!({"message":{"role":"assistant","content":"ack"},"finish_reason":"stop"})
                });
                    Json(json!({
                        "choices":[choice],
                        "usage":{"prompt_tokens":10,"completion_tokens":1,"total_tokens":11}
                    }))
                }
            }),
        );
        let model = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let service =
            LocalService::open(directory, "127.0.0.1:0".parse().unwrap(), transport::AUTH)
                .await
                .unwrap();
        let address = service.local_addr().unwrap();
        let gateway = service.artifact_gateway();
        let route = LoopbackModelProvider::new(upstream, "model-a", Some("fixture")).unwrap();
        let (stop, closed) = oneshot::channel();
        let server = tokio::spawn(
            service.serve_with_loopback_model(route, gateway, None, async {
                let _ = closed.await;
            }),
        );
        let workspace: String =
            form_urlencoded::byte_serialize(directory.to_str().unwrap().as_bytes()).collect();
        let events = Events::open(address, &workspace).await;
        let created = send(
            address,
            "POST",
            &format!("/api/v2/session?directory={workspace}"),
            json!({"title":"Queue e2e"}),
            200,
        )
        .await;
        let sid = created["id"].as_str().unwrap().to_owned();
        Self {
            workspace: directory.to_owned(),
            address,
            sid,
            events,
            calls,
            stop,
            server,
            model,
        }
    }

    /// 对当前会话发起请求。
    pub async fn request(&self, method: &str, path: &str, body: Value, code: u16) -> Value {
        send(
            self.address,
            method,
            &format!("/api/v2/session/{}/{path}", self.sid),
            body,
            code,
        )
        .await
    }

    /// 先登记手动压缩意图，不启动压缩。
    pub async fn enqueue_compact(&self) -> String {
        let result = self
            .request(
                "POST",
                "queue",
                json!({"kind":"command","name":"compact","arguments":model()}),
                202,
            )
            .await;
        result["commandUuid"].as_str().unwrap().to_owned()
    }

    /// 模拟客户端在忙时携带 queued 标记提交普通 Prompt。
    pub async fn prompt(&self, text: &str) -> String {
        self.submit(text, Some(true)).await
    }

    /// 在已有 Run 或命令阻挡时提交，核对真实等待项的队列标识。
    pub async fn submit(&self, text: &str, queued: Option<bool>) -> String {
        let mut body = json!({"parts":[{"type":"text","text":text}],"model":model()});
        if let Some(queued) = queued {
            body["queued"] = json!(queued);
        }
        self.submit_body(body).await
    }

    /// 核对等待回执，返回可与消费事件对账的原始标识。
    pub async fn submit_body(&self, body: Value) -> String {
        let result = self.request("POST", "prompt_async", body, 202).await;
        assert_eq!(result["status"], "queued", "{result}");
        result["commandUuid"]
            .as_str()
            .expect("queued ID")
            .to_owned()
    }

    /// 空闲会话立即返回真实 Run 和消息标识，不签发排队回执。
    pub async fn start_body(&self, body: Value) -> String {
        let result = self.request("POST", "prompt_async", body, 202).await;
        let receipt: AcceptedPromptResponse = serde_json::from_value(result).unwrap();
        assert_eq!(receipt.status, AcceptedPromptResponseStatus::Started);
        assert!(receipt.command_uuid.is_none());
        assert!(!receipt.message_id.is_empty());
        assert!(!receipt.prompt_id.is_empty());
        receipt.prompt_id
    }

    /// 即使传入 queued=true，空闲首项仍能直接启动。
    pub async fn start_next_run(&self, text: &str) -> String {
        self.start_body(json!({
            "parts":[{"type":"text","text":text}],"model":model(),"queued":true
        }))
        .await
    }

    /// 删除尚未领取的客户项。
    pub async fn remove(&self, id: &str) {
        assert_eq!(
            self.request("DELETE", &format!("queue/{id}"), Value::Null, 200)
                .await,
            true
        );
    }

    /// 下一条队列事件必须是指定快照，禁止跳过额外的消费事件。
    pub async fn snapshot(&mut self, ids: &[&str]) {
        let event = self
            .events
            .next(&self.sid, "session.queued_command_snapshot")
            .await;
        let actual: Vec<_> = event["queue"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["commandUuid"].as_str().unwrap())
            .collect();
        assert_eq!(actual, ids);
    }

    /// 事件携带的 ID、文本均须与该次提交一致。
    pub async fn consumed(&mut self, id: &str, text: &str) {
        self.batch(&[id], &[text]).await;
    }

    /// 连续插队的输入须按受理顺序合并在同一条确认事件内。
    pub async fn batch(&mut self, ids: &[&str], texts: &[&str]) {
        let event = self
            .events
            .next(&self.sid, "session.queued_command_consumed")
            .await;
        assert_eq!(event["commandUuids"], json!(ids));
        assert_eq!(event["texts"], json!(texts));
        assert_eq!(event["queuedAts"].as_array().unwrap().len(), ids.len());
    }

    /// 模型仍然在线，但没有越过命令的调用。
    pub fn assert_no_call(&mut self) {
        assert!(matches!(
            self.calls.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
    }

    /// 核实模型实际收到的末条消息，允许其返回。
    pub async fn answer(&mut self, text: &str) {
        self.hold(text).await.send(None).unwrap();
    }

    /// 等待模型真实收到目标输入，返回控制当前回复时机的许可。
    pub async fn hold(&mut self, text: &str) -> oneshot::Sender<Option<Value>> {
        let (body, release) = timeout(LIMIT, self.calls.recv()).await.unwrap().unwrap();
        let last = body["messages"].as_array().unwrap().last().unwrap();
        assert!(last["content"].to_string().contains(text), "{last}");
        release
    }

    /// 在摘要调用期间阻塞模型，确保下一个用户输入不会提前送达。
    pub async fn summarize(&mut self) -> Value {
        let path = format!("/api/v2/session/{}/summarize", self.sid);
        let response = send(self.address, "POST", &path, model(), 200);
        tokio::pin!(response);
        // 摘要与近期轨迹是并行调用，二者都不能包含后继输入。
        for _ in 0..2 {
            tokio::select! {
                result = &mut response => panic!("missing summary model call: {result}"),
                call = self.calls.recv() => {
                    let (body, release) = call.unwrap();
                    let messages = body["messages"].as_array().unwrap().last().unwrap()["content"].to_string();
                    assert!(messages.contains("P2"));
                    assert!(!messages.contains("P3"),"P3 crossed the compact barrier");
                    release.send(None).unwrap();
                }
            }
        }
        response.await
    }

    /// v1 接管后必须立即回执，不能等待被测试屏障阻塞的模型。
    pub async fn summarize_v1(&self) {
        let path = format!("/api/v1/session/{}/summarize", self.sid);
        assert_eq!(send(self.address, "POST", &path, model(), 200).await, true);
    }

    /// 确认本次手动压缩的摘要消息标识。
    pub async fn compaction_started(&mut self) -> String {
        let event = self
            .events
            .next(&self.sid, "session.next.compaction.started")
            .await;
        assert_eq!(event["reason"], "manual");
        event["messageID"].as_str().unwrap().to_owned()
    }

    /// 使用开始事件的标识校验结束事件，取消不应产生错误摘要。
    pub async fn compaction_ended(&mut self, id: &str) -> Value {
        let event = self
            .events
            .next(&self.sid, "session.next.compaction.ended")
            .await;
        assert_eq!(event["messageID"], id);
        assert_eq!(event["reason"], "manual");
        assert!(event["error"].is_null(), "{event}");
        event
    }

    /// 手动摘要的正文、终态和 HTTP 回执必须一致，提交事件必须早于后继消费。
    pub async fn compacted(&mut self, summary: &Value) {
        let id = self.compaction_started().await;
        let delta = self
            .events
            .next(&self.sid, "session.next.compaction.delta")
            .await;
        assert_eq!(delta["messageID"], id);
        let ended = self.compaction_ended(&id).await;
        assert_eq!(delta["text"], ended["summaryText"]);
        assert_eq!(ended["summaryText"], summary["summaryText"]);
        let event = self.events.next(&self.sid, "session.compacted").await;
        assert_eq!(event["trigger"], "manual");
    }

    /// 等待宿主关闭，避免服务和模型跨用例存活。
    pub async fn finish(mut self, runs: usize) {
        self.events.idle(&self.sid, runs).await;
        self.shutdown().await;
    }

    /// 最后一条事件已经核对完毕，停止 HTTP 宿主与回环服务。
    pub async fn shutdown(self) {
        drop(self.events);
        self.stop.send(()).unwrap();
        timeout(LIMIT, self.server).await.unwrap().unwrap().unwrap();
        self.model.abort();
    }
}
