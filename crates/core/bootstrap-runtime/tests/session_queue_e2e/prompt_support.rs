//! 通过客户端可见的接口对账 Run 标识、模型输入、取消和状态。
use super::{Host, LIMIT, Value, json, oneshot, timeout, transport::exchange};

/// 已到达回环模型的请求；持有回复许可期间当前 Turn 不能结束。
pub struct Turn {
    /// 只接受本次请求已声明的工具。
    tools: Vec<String>,
    /// 控制首轮的真实 HTTP 响应。
    reply: oneshot::Sender<Option<Value>>,
}

impl Turn {
    /// 在当前 Run 发起一次工具调用，用真实工具结果驱动下一 Turn。
    pub fn tool(self, name: &str, arguments: Value) {
        assert!(
            self.tools.iter().any(|t| t == name),
            "{name} not in {:?}",
            self.tools
        );
        self.reply
            .send(Some(json!({"finish_reason":"tool_calls","message":{
                "role":"assistant","content":null,"tool_calls":[{
                    "id":"queue-tool","type":"function","function":{
                        "name":name,"arguments":arguments.to_string()
                    }
                }]
            }})))
            .unwrap();
    }
}

impl Host {
    /// 等首项提交和接管，模型停在首轮，不靠定时器猜测可插队时机。
    pub async fn start_prompt(&mut self, text: &str) -> (String, Turn) {
        let id = self
            .start_body(json!({
                "parts":[{"type":"text","text":text}],"model":super::model()
            }))
            .await;
        self.first_turn(&id, text).await
    }

    /// 切换到默认审批模式，使用工作区内的临时目标触发真实工具审批。
    pub async fn ask_to_write(&mut self) -> (String, String) {
        let text = "permission-check";
        let id = self.start_body(json!({
            "parts":[{"type":"text","text":text}],"model":super::model(),"permission_mode":"default"
        })).await;
        let (run, turn) = self.first_turn(&id, text).await;
        let path = self.workspace.join("queue-approval.txt");
        turn.tool("Write", json!({"file_path":path,"content":"queue test"}));
        let asked = self.events.next(&self.sid, "permission.asked").await;
        assert_eq!(asked["permission"], "Write");
        (run, asked["id"].as_str().unwrap().to_owned())
    }

    /// 根据审批事件的标识拒绝写入并核对真实回复，不允许发生文件副作用。
    pub async fn reject_write(&mut self, id: &str) {
        let path = format!("/api/v2/permission/{id}/reply");
        let result = super::send(self.address, "POST", &path, json!({"reply":"reject"}), 200).await;
        assert_eq!(result, true);
        let replied = self.events.next(&self.sid, "permission.replied").await;
        assert_eq!(replied["requestID"], id);
        assert_eq!(replied["reply"], "reject");
    }

    /// 核实被拒绝的调用未写文件。
    pub fn assert_no_write(&self) {
        assert!(
            !self
                .workspace
                .join("queue-approval.txt")
                .try_exists()
                .unwrap()
        );
    }

    /// 首个状态前禁止出现排队事件，并核对首轮模型输入和回执中的 Run。
    async fn first_turn(&mut self, id: &str, text: &str) -> (String, Turn) {
        self.states(&["busy"]).await;
        let (body, reply) = timeout(LIMIT, self.calls.recv()).await.unwrap().unwrap();
        let last = body["messages"].as_array().unwrap().last().unwrap();
        assert!(last["content"].to_string().contains(text));
        let tools = body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["function"]["name"].as_str().map(str::to_owned))
            .collect();
        let active = self.status("busy").await.unwrap();
        assert_eq!(active, id);
        (active, Turn { tools, reply })
    }

    /// 每次读取都用目标会话请求 Run 头，Idle 必须没有活动标识。
    pub async fn status(&self, expected: &str) -> Option<String> {
        let (headers, body) = exchange(
            self.address,
            "GET",
            "/api/v2/session/status",
            Value::Null,
            200,
            Some(("x-codeagent-run-session", &self.sid)),
        )
        .await;
        assert_eq!(headers["cache-control"], "no-store");
        assert_eq!(body[&self.sid]["type"], expected, "{body}");
        let run = headers
            .get("x-codeagent-active-run")
            .map(|v| v.to_str().unwrap().to_owned());
        assert_eq!(run.is_some(), expected != "idle");
        run
    }

    /// 在可重现的模型屏障位置核对所有已发布的状态。
    pub async fn states(&mut self, expected: &[&str]) {
        self.events.statuses(&self.sid, expected).await;
    }

    /// 只中断指定 Run；旧标识必须返回冲突。
    pub async fn abort_run(&self, run: &str, code: u16) {
        let path = format!("/api/v2/session/{}/abort", self.sid);
        let (_, body) = exchange(
            self.address,
            "POST",
            &path,
            json!({}),
            code,
            Some(("x-codeagent-expected-run", run)),
        )
        .await;
        if code == 200 {
            assert_eq!(body["aborted"], true);
        } else {
            assert_eq!(body["code"], "conflict");
        }
    }

    /// 用户中断有独立的 SSE 终态，不能将任意模型失败当作中断。
    pub async fn aborted(&mut self) {
        let event = self.events.next(&self.sid, "session.error").await;
        assert_eq!(event["result"], "aborted");
        assert_eq!(event["error"]["name"], "MessageAbortedError");
    }

    /// 在真实后继请求中逐条确认插队输入的顺序和唯一性。
    pub async fn inspect_turn(
        &mut self,
        present: &[&str],
        absent: &[&str],
    ) -> oneshot::Sender<Option<Value>> {
        let (body, reply) = timeout(LIMIT, self.calls.recv()).await.unwrap().unwrap();
        let transcript = body["messages"].to_string();
        let mut cursor = 0;
        for text in present {
            assert_eq!(transcript.matches(text).count(), 1, "{text}");
            let index = transcript.find(text).unwrap();
            assert!(index >= cursor, "out of order: {text}");
            cursor = index + text.len();
        }
        for text in absent {
            assert!(!transcript.contains(text), "unexpected input: {text}");
        }
        reply
    }
}
