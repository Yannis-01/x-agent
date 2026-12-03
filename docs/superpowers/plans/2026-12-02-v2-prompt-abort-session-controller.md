# V2 Prompt 提交与 Abort 传输层 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 把 prompt 提交迁到 `/api/v2/session/{id}/prompt_async`，实现 `/api/v2/session/{id}/abort`，并让 Web 提交/停止按钮使用新接口。

**Architecture:** HTTP handler 只做提取；新增 bootstrap `SessionController` 吸收 v2 wire DTO、会话可见性和错误映射；`Prompt` 契约增加 `parts` 并原样透传到 Loop；Web API 客户端支持 v2 基址，新增停止按钮与本地提示。

**Tech Stack:** Rust 2024、axum 0.8、serde、Node.js ESM、node:test。

**Spec:** `docs/superpowers/specs/2026-12-02-v2-prompt-abort-session-controller-design.md`

## Global Constraints

- 只在 `crates/core/**` 与 `clients/web/**` 改生产代码；不修改 Cordis。
- 命名要表达生命周期与职责；用 `request_identity`、`prompt_request`、`request_query`、`prompt_outstanding_count`，不要用 `data`、`result`、`tmp`、`item`。
- `agent-runtime` 插件不得依赖 `core-wire`；v2 wire DTO 只在 bootstrap/controller 使用。
- 删除 `/api/v1/sessions/{session_id}/promptAsync`，旧路径必须返回 404。
- abort 是 session 级：只停当前 Run，排队项继续；HTTP 返回 200 JSON 布尔。
- 不新增依赖；不修改 v1/v2 OpenAPI 契约。
- 不自动提交或清理：所有改动留在隔离工作树，由用户在验收条决定提交或放弃；最终建议提交信息放在 `worktree_ready_for_review`。
- 测试文件布局遵循 `python -B scripts/check_test_layout.py`。

## Review Focus

1. file/agent/subtask part 在映射后不能丢失 → Task 2 的 `prompt_from_parts_preserves_all_part_kinds`。
2. abort 后排队中的提交必须继续执行 → Task 5 的 `abort_interrupts_only_the_active_run_and_queue_continues`。
3. 没有活动 Run 时 abort 返回 `false`，不能 404/500 → Task 5 的 `abort_without_active_run_returns_false`。
4. 浏览器 abort 请求必须带正文 `{}` 才能携带 CSRF 头 → Task 6 的 `abortSession` 测试；Task 7 的浏览器用例复核。
5. 旧 v1 prompt 路由必须消失 → Task 4 的 `legacy_v1_prompt_route_is_gone`。

---

### Task 1: 扩展 `Prompt` 契约接收 parts

**Files:**
- Modify: `crates/core/contracts/core-contracts/src/execution-and-scheduling/runtime.rs:21-36`（`Prompt` 定义）
- Test: `crates/core/contracts/core-contracts/tests/execution_and_scheduling.rs`

**Interfaces:**
- Consumes: 现有 `Attachment`、`AgentExtras`。
- Produces: `Prompt { text, attachments, parts }`；`PromptPart::{Text { text }, File { id, media_type, filename, url, source }, Agent { name, prompt, extras }, Subtask { description, extras }}`；`Prompt::text()` 保持 `parts` 为空。

- [ ] **Step 1: 写失败测试**

在 `tests/execution_and_scheduling.rs` 增加：

```rust
#[test]
fn prompt_parts_round_trip_and_default_empty() {
    let plain = Prompt::text("hello");
    assert!(plain.parts.is_empty());

    let prompt = Prompt {
        text: "hello".into(),
        attachments: Vec::new(),
        parts: vec![
            PromptPart::Text { text: "hello".into() },
            PromptPart::File {
                id: Some("file-1".into()),
                media_type: "text/plain".into(),
                filename: Some("note.txt".into()),
                url: "file:///note.txt".into(),
                source: None,
            },
            PromptPart::Agent {
                name: "helper".into(),
                prompt: Some("do it".into()),
                extras: Default::default(),
            },
            PromptPart::Subtask {
                description: Some("subtask".into()),
                extras: Default::default(),
            },
        ],
    };
    let encoded = serde_json::to_string(&prompt).unwrap();
    let decoded: Prompt = serde_json::from_str(&encoded).unwrap();
    assert_eq!(decoded, prompt);
    assert!(serde_json::from_str::<Prompt>(r#"{"text":"hello"}"#).unwrap().parts.is_empty());
}
```

- [ ] **Step 2: 运行并确认失败**

Run: `cargo test -p core-contracts --test execution_and_scheduling prompt_parts_round_trip_and_default_empty`
Expected: FAIL，报 `PromptPart` 或 `parts` 不存在。

- [ ] **Step 3: 实现契约**

在 `runtime.rs` 的 `Prompt` 中增加：

```rust
#[serde(default)]
pub parts: Vec<PromptPart>,
```

并在 `Prompt` 后新增 `PromptPart`：

```rust
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum PromptPart {
    Text { text: String },
    File {
        id: Option<String>,
        media_type: String,
        filename: Option<String>,
        url: String,
        source: Option<AgentExtras>,
    },
    Agent {
        name: String,
        prompt: Option<String>,
        extras: AgentExtras,
    },
    Subtask {
        description: Option<String>,
        extras: AgentExtras,
    },
}
```

`Prompt::text()` 不变，依靠 `Default` 让 `parts` 为空。补一行文档注释：`parts` 是随输入透传的结构化片段，Runtime 与 Loop 不解释。

- [ ] **Step 4: 运行并确认通过**

Run: `cargo test -p core-contracts --test execution_and_scheduling prompt_parts_round_trip_and_default_empty`
Expected: PASS。

---

### Task 2: 纯函数映射 v2 parts 到 `Prompt`

**Files:**
- Create: `crates/core/bootstrap/src/session_controller.rs`
- Test: `crates/core/bootstrap/tests/unit/session_controller/tests.rs`
- Modify: `crates/core/bootstrap/tests/unit/tests.rs`
- Modify: `crates/core/bootstrap/src/lib.rs`（先加 `mod session_controller;`）

**Interfaces:**
- Consumes: `core_wire::requests::prompt::PromptAsyncRequestPartsItem`；`core_contracts::execution_and_scheduling::{Prompt, PromptPart}`。
- Produces: `pub(crate) enum PromptInputError { EmptyParts, EmptyText }`；`pub(crate) fn prompt_from_parts(parts: Vec<PromptAsyncRequestPartsItem>) -> Result<Prompt, PromptInputError>`。
- `PromptInputError` 由 Task 4 映射为 400。

- [ ] **Step 1: 写失败测试**

在 `tests/unit/session_controller/tests.rs` 写三组断言（按 `tests/unit/tests.rs` 的模块约定，用 `crate::session_controller::prompt_from_parts`）：

```rust
use crate::session_controller::{prompt_from_parts, PromptInputError};
use core_contracts::execution_and_scheduling::PromptPart;
use core_wire::requests::prompt::{
    PromptAsyncRequestPartsItem, PromptAsyncRequestPartsItemAgent,
    PromptAsyncRequestPartsItemAgentType, PromptAsyncRequestPartsItemFile,
    PromptAsyncRequestPartsItemFileType, PromptAsyncRequestPartsItemSubtask,
    PromptAsyncRequestPartsItemSubtaskType, PromptAsyncRequestPartsItemText,
    PromptAsyncRequestPartsItemTextType,
};

fn text(value: &str) -> PromptAsyncRequestPartsItem {
    PromptAsyncRequestPartsItem::Text(PromptAsyncRequestPartsItemText {
        field_type: PromptAsyncRequestPartsItemTextType::Text,
        text: value.into(),
    })
}

#[test]
fn prompt_from_parts_maps_text_and_joins_with_newline() {
    let prompt = prompt_from_parts(vec![text("first"), text("second")]).unwrap();
    assert_eq!(prompt.text, "first\nsecond");
    assert_eq!(
        prompt.parts,
        vec![
            PromptPart::Text { text: "first".into() },
            PromptPart::Text { text: "second".into() },
        ]
    );
}

#[test]
fn prompt_from_parts_preserves_all_part_kinds() {
    let file = PromptAsyncRequestPartsItem::File(PromptAsyncRequestPartsItemFile {
        id: Some("file-1".into()),
        field_type: PromptAsyncRequestPartsItemFileType::File,
        mime: "text/plain".into(),
        filename: Some("note.txt".into()),
        url: "file:///note.txt".into(),
        source: None,
    });
    let agent = PromptAsyncRequestPartsItem::Agent(PromptAsyncRequestPartsItemAgent {
        field_type: PromptAsyncRequestPartsItemAgentType::Agent,
        name: "helper".into(),
        prompt: Some("do it".into()),
        additional_properties: Default::default(),
    });
    let subtask = PromptAsyncRequestPartsItem::Subtask(PromptAsyncRequestPartsItemSubtask {
        field_type: PromptAsyncRequestPartsItemSubtaskType::Subtask,
        description: Some("subtask".into()),
        additional_properties: Default::default(),
    });
    let prompt = prompt_from_parts(vec![text("hello"), file, agent, subtask]).unwrap();
    assert_eq!(prompt.text, "hello");
    assert_eq!(prompt.parts.len(), 4);
    assert!(matches!(&prompt.parts[1], PromptPart::File { media_type, .. } if media_type == "text/plain"));
    assert!(matches!(&prompt.parts[2], PromptPart::Agent { name, .. } if name == "helper"));
    assert!(matches!(&prompt.parts[3], PromptPart::Subtask { .. }));
}

#[test]
fn prompt_from_parts_rejects_empty_parts_and_blank_text() {
    assert!(matches!(prompt_from_parts(Vec::new()).unwrap_err(), PromptInputError::EmptyParts));
    assert!(matches!(
        prompt_from_parts(vec![text("   ")]).unwrap_err(),
        PromptInputError::EmptyText
    ));
}
```

- [ ] **Step 2: 运行并确认失败**

Run: `cargo test -p core-bootstrap --lib prompt_from_parts`
Expected: FAIL，报 `session_controller` 模块或函数不存在。

- [ ] **Step 3: 实现映射**

在 `session_controller.rs`：

```rust
use core_contracts::execution_and_scheduling::{Prompt, PromptPart};
use core_wire::requests::prompt::PromptAsyncRequestPartsItem;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PromptInputError {
    EmptyParts,
    EmptyText,
}

pub(crate) fn prompt_from_parts(
    parts: Vec<PromptAsyncRequestPartsItem>,
) -> Result<Prompt, PromptInputError> {
    if parts.is_empty() {
        return Err(PromptInputError::EmptyParts);
    }
    let mut text_fragments = Vec::new();
    let mut prompt_parts = Vec::with_capacity(parts.len());
    for part in parts {
        match part {
            PromptAsyncRequestPartsItem::Text(part) => {
                if !part.text.trim().is_empty() {
                    text_fragments.push(part.text.clone());
                }
                prompt_parts.push(PromptPart::Text { text: part.text });
            }
            // File / Agent / Subtask 逐字段搬运，保留 original 顺序。
        }
    }
    if text_fragments.is_empty() {
        return Err(PromptInputError::EmptyText);
    }
    Ok(Prompt {
        text: text_fragments.join("\n"),
        attachments: Vec::new(),
        parts: prompt_parts,
    })
}
```

File 映射：`media_type: part.mime`、`source: part.source`。Agent/Subtask 映射：`extras: part.additional_properties`。注释写明“非文本 part 只透传，不参与 text”。

- [ ] **Step 4: 运行并确认通过**

Run: `cargo test -p core-bootstrap --lib prompt_from_parts`
Expected: PASS。

---

### Task 3: 验证 Runtime 把 parts 透传到 Loop

**Files:**
- Modify: `crates/core/plugins/execution-and-scheduling/agent-runtime/tests/loop.rs`

**Interfaces:**
- Consumes: Task 1 的 `Prompt.parts`；现有 `EngineFactory`、`ContextAssemblyDelegate`、`EmptyDelegates`。
- Produces: 回归测试，无生产代码变化。

- [ ] **Step 1: 写回归测试**

在 `tests/loop.rs` 增加：

```rust
#[derive(Clone)]
struct RecordingAssembly(Arc<Mutex<Vec<PromptPart>>>);

impl ContextAssemblyDelegate for RecordingAssembly {
    async fn execute_context_assembly(
        &self,
        input: ContextAssemblyInput,
        _: CancellationToken,
    ) -> Result<ContextAssemblyOutput, ContextAssemblyError> {
        *self.0.lock().unwrap() = input.prompt.parts.clone();
        Ok(ContextAssemblyOutput {
            messages: vec![core_contracts::KernelMessage::User(input.prompt.text)],
            ..Default::default()
        })
    }
}

#[tokio::test]
async fn runtime_passes_prompt_parts_to_context_assembly() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut loop_input = input();
    loop_input.prompt.parts = vec![
        PromptPart::Text { text: "hello".into() },
        PromptPart::File {
            id: None,
            media_type: "image/png".into(),
            filename: None,
            url: "file:///image.png".into(),
            source: None,
        },
    ];
    let report = EngineFactory::new(
        RecordingAssembly(seen.clone()),
        EmptyDelegates,
        EmptyDelegates,
    )
    .create(loop_input)
    .unwrap()
    .run()
    .await;
    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert_eq!(seen.lock().unwrap().len(), 2);
    assert!(matches!(seen.lock().unwrap()[1], PromptPart::File { .. }));
}
```

- [ ] **Step 2: 运行**

Run: `cargo test -p codeagent-plugin-agent-runtime --test loop runtime_passes_prompt_parts_to_context_assembly`
Expected: PASS（Task 1 已提供字段；本测试锁定透传行为）。若测试失败，说明 `LoopInput`/`ContextAssemblyInput` 没有携带整份 `Prompt`，回到 Task 1 检查。

---

### Task 4: 实现 `/api/v2/session/{id}/prompt_async`

**Files:**
- Create: `crates/core/bootstrap/src/session_prompt_async.rs`
- Modify: `crates/core/bootstrap/src/session_controller.rs`（补齐 `SessionController`、鉴权、会话可见性、回执映射、错误映射）
- Modify: `crates/core/bootstrap/src/lib.rs`
- Delete: `crates/core/bootstrap/src/prompt_async.rs`
- Test: `crates/core/bootstrap/tests/unit/session_prompt_async/tests.rs`（由 `tests/unit/prompt_async/tests.rs` 迁移）
- Modify: `crates/core/bootstrap/tests/unit/tests.rs`
- Delete: `crates/core/bootstrap/tests/unit/prompt_async/`

**Interfaces:**
- Consumes: Task 2 的 `prompt_from_parts`；`ServerState.agent_runtime`；`RequestIdentity`。
- Produces:
  - `session_prompt_async::PATH = "/api/v2/session/{session_id}/prompt_async"`。
  - `SessionController::submit_prompt(&self, request_identity: &RequestIdentity, session_id: &str, request_query: SessionPromptAsyncQuery, prompt_request: PromptAsyncRequest) -> ControllerResult<AcceptedPromptResponse>`。
  - `ControllerResult<T> = Result<T, axum::response::Response>`。
  - `SessionController::require_write_identity(&ServerState, &HeaderMap) -> Result<RequestIdentity, Response>`（或等价的自由函数）。

**实现要点：**

1. `submit_prompt` 顺序：校验 session_id（trim）→ `check_session` → `prompt_from_parts` → `RunAgentRequest::new(SessionId::from(session_id), prompt, AgentOptions::new(AgentId::new(session_id.clone()), "assistant"))` → `runtime.run_agent` → `receipt_for`。
2. `receipt_for` 按设计 §5.2：
   - `Started { run_id }` → `status=Started`、`prompt_id=run_id`、`message_id=request.message_id.unwrap_or(submission_id)`、`command_uuid=None`。
   - `Queued { position }` → `status=Queued`、`prompt_id=""`、`message_id=""`、`command_uuid=Some(submission_id)`。
   - `workspace_id = request_query.workspace.unwrap_or_else(|| "workspace-local".into())`。
3. `check_session` 从旧 `prompt_async.rs` 原样迁移（`SessionAccess` 枚举、`spawn_blocking`、恢复隔离判断）。
4. 错误映射从旧 `prompt_async.rs` 的 `agent_error_response` 迁移，但去掉 `request_id` 参数；`problem`/`not_found`/`unavailable` 也迁到 controller。
5. handler：

```rust
pub(crate) const PATH: &str = "/api/v2/session/{session_id}/prompt_async";

pub(crate) async fn submit(
    State(state): State<ServerState>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
    Query(request_query): Query<SessionPromptAsyncQuery>,
    WriteJson(prompt_request): WriteJson<PromptAsyncRequest>,
) -> Response {
    let request_identity = match crate::session_controller::require_write_identity(&state, &headers) {
        Ok(identity) => identity,
        Err(response) => return response,
    };
    match crate::session_controller::SessionController::new(&state)
        .submit_prompt(&request_identity, &session_id, request_query, prompt_request)
        .await
    {
        Ok(receipt) => (StatusCode::ACCEPTED, Json(receipt)).into_response(),
        Err(response) => response,
    }
}
```

6. `lib.rs`：`mod session_controller; mod session_prompt_async;`，删除 `mod prompt_async;`；注册 `session_prompt_async::PATH`，正文限额 64 KiB；删除 v1 路由；capabilities 保留 `"prompt_async"`。

**测试（迁移后）：**

- `prompt_async_requires_write_auth_and_a_visible_session`：无 token 401；不可见会话 404；已创建会话 202。
- `prompt_async_rejects_blank_parts_and_unknown_fields`：`{"parts":[]}` 400；`{"parts":[{"type":"text","text":"  "}]}` 400；`{"parts":[],"unknown":true}` 400；`/api/v2/session/%20s%20/prompt_async` 400。
- `prompt_async_starts_a_loop_and_returns_a_v2_receipt`：202；反序列化为 `core_wire::responses::prompt::AcceptedPromptResponse`；`session_id=="s"`、`status==Started`、`prompt_id` 非空、`message_id` 非空、`workspace_id=="workspace-local"`；用 `state.agent_runtime.get(&"s".into()).unwrap().wait_run(receipt.prompt_id.into())` 验证 `LoopOutcome::Completed` 与 `reply=="echo: hello"`。
- `prompt_async_rejects_recovery_isolated_sessions`：409。
- `prompt_async_maps_capacity_exhaustion_to_resource_exhausted`：429。
- `legacy_v1_prompt_route_is_gone`：`POST /api/v1/sessions/s/promptAsync` 404。

- [ ] **Step 1: 迁移并改写测试，先运行确认失败**

Run: `cargo test -p core-bootstrap --lib prompt_async`
Expected: FAIL（新路径 404 或 `session_prompt_async` 模块不存在）。

- [ ] **Step 2: 实现 controller 的 prompt 提交路径与 handler**

按上面的顺序与映射实现；旧模块删除。

- [ ] **Step 3: 注册路由并运行**

Run: `cargo test -p core-bootstrap --lib prompt_async`
Expected: PASS。

- [ ] **Step 4: 全量确认 bootstrap 不回归**

Run: `cargo test -p core-bootstrap`
Expected: PASS。

---

### Task 5: 实现 `/api/v2/session/{id}/abort`

**Files:**
- Create: `crates/core/bootstrap/src/session_abort.rs`
- Modify: `crates/core/bootstrap/src/session_controller.rs`（新增 `abort_active_run`）
- Modify: `crates/core/bootstrap/src/lib.rs`（模块、路由、capabilities 增加 `session_abort`）
- Test: `crates/core/bootstrap/tests/unit/session_abort/tests.rs`
- Modify: `crates/core/bootstrap/tests/unit/tests.rs`

**Interfaces:**
- Consumes: `ServerState.agent_runtime.abort(&SessionId)`、Task 4 的 `check_session`/错误映射。
- Produces: `session_abort::PATH = "/api/v2/session/{session_id}/abort"`；`SessionController::abort_active_run(&self, request_identity: &RequestIdentity, session_id: &str) -> ControllerResult<bool>`。

**映射（设计 §5.3）：**

```rust
let accepted = match self.server_state.agent_runtime.abort(&SessionId::from(session_id)).await {
    Ok(receipt) => matches!(
        receipt.disposition,
        AbortDisposition::Accepted | AbortDisposition::AlreadyInterrupting
    ),
    Err(AgentError::NotFound | AgentError::Disposed | AgentError::Closing) => false,
    Err(error) => return Err(agent_error_response(error)),
};
Ok(accepted)
```

handler：

```rust
pub(crate) const PATH: &str = "/api/v2/session/{session_id}/abort";

pub(crate) async fn abort_active_run(
    State(state): State<ServerState>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let request_identity = match crate::session_controller::require_write_identity(&state, &headers) {
        Ok(identity) => identity,
        Err(response) => return response,
    };
    match crate::session_controller::SessionController::new(&state)
        .abort_active_run(&request_identity, &session_id)
        .await
    {
        Ok(accepted) => (StatusCode::OK, Json(accepted)).into_response(),
        Err(response) => response,
    }
}
```

**测试模型（放在测试文件内）：**

```rust
#[derive(Clone)]
struct BlockingModel {
    calls: Arc<AtomicUsize>,
    entered: Arc<Notify>,
    release: Arc<Notify>,
}

impl ModelRequestDelegate for BlockingModel {
    async fn execute_model_request(
        &self,
        _: ModelRequestInput,
        _: CancellationToken,
    ) -> Result<ModelRequestOutput, ModelRequestFailure> {
        if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
            self.entered.notify_one();
            // 故意不响应取消令牌，让第一个 Run 停在模型阶段，便于两次 abort。
            self.release.notified().await;
        }
        Ok(ModelRequestOutput {
            submitted: true,
            response: "released".into(),
            ..Default::default()
        })
    }
}
```

**测试：**

- `abort_requires_write_auth_and_a_visible_session`：无 token 401；不可见 404。
- `abort_without_active_run_returns_false`：创建会话后直接 POST abort → 200 `false`。
- `abort_interrupts_the_active_run`：提交 prompt → 等 `entered` → abort → 200 `true` → 释放 → `wait_run(prompt_id)` 为 `LoopOutcome::Interrupted`。
- `abort_interrupts_only_the_active_run_and_queue_continues`：提交 A（`started`）→ 等 `entered`；提交 B（`queued`，`commandUuid` 为 submission_id）；abort A → `true`；释放；A 的 `wait_run` 为 `Interrupted`；用 B 的 `command_uuid` 解析 `SubmissionId` 调 `handle.wait`，断言 `SubmissionOutcome::Executed(run)` 且 `run.outcome == LoopOutcome::Completed`。
- `abort_is_idempotent_while_interrupting`：第一次 abort `true`；第二次仍 `true`（模型未释放，Run 仍在 active）；释放并等待 `Interrupted`。

- [ ] **Step 1: 写测试并确认失败**

Run: `cargo test -p core-bootstrap --lib abort`
Expected: FAIL（路由 404）。

- [ ] **Step 2: 实现 controller abort、handler、路由与 capability**

- [ ] **Step 3: 运行并确认通过**

Run: `cargo test -p core-bootstrap --lib abort`
Expected: PASS。

- [ ] **Step 4: 全量确认**

Run: `cargo test -p core-bootstrap`
Expected: PASS。

---

### Task 6: Web API 客户端支持 v2 prompt 与 abort

**Files:**
- Modify: `clients/web/api.mjs:224-253`（`#request`）、`clients/web/api.mjs:675-686`（`submitPrompt`）
- Test: `clients/web/tests/commands.test.mjs`

**Interfaces:**
- `#request(path, { ..., apiVersion = 1 })`，只接受 1 或 2，前缀分别为 `/api/v1`、`/api/v2`。
- `submitPrompt(sessionId, promptText, signal)` → `POST /api/v2/session/{id}/prompt_async`，正文 `{ parts: [{ type: "text", text: promptText }] }`；校验并返回 `AcceptedPromptResponse` JSON。
- `abortSession(sessionId, signal)` → `POST /api/v2/session/{id}/abort`，正文 `{}`；只接受布尔。

**校验细节：**

```js
function validatePromptReceipt(receipt, sessionId) {
    if (receipt?.session_id !== sessionId
        || !["started", "queued"].includes(receipt.status)
        || typeof receipt.prompt_id !== "string"
        || typeof receipt.message_id !== "string"
        || typeof receipt.workspace_id !== "string"
        || (receipt.status === "started" && !receipt.prompt_id)
        || (receipt.status === "queued" && !receipt.commandUuid)) {
        throw new Error("服务端返回了无效的 prompt 回执。");
    }
    return receipt;
}
```

**测试：**

1. `submitPrompt 使用 v2 路径与 parts 正文并校验回执`：
   mock `fetch` 断言 `path === "/api/v2/session/s/prompt_async"`，`JSON.parse(options.body)` 为 `{ parts: [{ type: "text", text: "输入" }] }`；返回 `{ session_id: "s", prompt_id: "run-1", message_id: "msg-1", status: "started", workspace_id: "workspace-local" }`；断言结果。
2. `submitPrompt 拒绝无效回执`：started 但 `prompt_id` 为空、session_id 不匹配、queued 但无 `commandUuid`。
3. `abortSession 发送空正文并只接受布尔`：
   mock 断言 `path === "/api/v2/session/s/abort"`，`JSON.parse(options.body)` 为 `{}`；返回 `true`；再返回 `"true"` 断言 reject。
4. 删除/更新旧的 `/api/v1/sessions/s/promptAsync` 断言。

- [ ] **Step 1: 改写测试并确认失败**

Run: `node --test clients/web/tests/commands.test.mjs`
Expected: FAIL（路径与正文不匹配）。

- [ ] **Step 2: 实现 `apiVersion`、`submitPrompt`、`abortSession`**

- [ ] **Step 3: 运行并确认通过**

Run: `node --test clients/web/tests/commands.test.mjs`
Expected: PASS。

---

### Task 7: Web 提交与停止按钮

**Files:**
- Create: `clients/web/prompt-activity.mjs`
- Test: `clients/web/tests/prompt-activity.test.mjs`
- Modify: `clients/web/index.html:240-246`
- Modify: `clients/web/main.mjs`（`openSession`、`startConnection`、`renderLifecycle`、提交 handler、停止 handler）
- Test (optional, skipped without Chrome): `clients/web/tests/browser.test.mjs`

**Interfaces:**
- `createPromptActivity() -> { outstandingCount: 0, abortPending: false }`
- `recordPromptSubmitted(activity)`
- `recordAbortAccepted(activity)`
- `recordAbortNotAccepted(activity)`
- `canAbortPrompt(activity, writable) -> boolean`

**UI 行为（设计 §7.2）：**

> 设计中的 `promptOutstandingCount` / `abortPending` 由 `prompt-activity.mjs` 的对象承载，语义不变；封装成模块是为了能用 `node:test` 覆盖排队与停止状态机。

- 会话对象增加 `promptActivity: createPromptActivity()`。
- 提交成功（`started` 或 `queued`）：`recordPromptSubmitted`；本地记录伪 Turn `turn_id = receipt.prompt_id || receipt.commandUuid`，状态 `Submitted`；清空输入。
- `renderLifecycle`：`ui["abort-run"].hidden = !(current.connection.promptAsync && current.connection.sessionAbort)`；`disabled = !canAbortPrompt(current.promptActivity, canWriteSession(current) && current.projection.acceptsTurns)`。
- 停止点击：`abortPending = true` → `abortSession` → `true` 时 `recordAbortAccepted` + notice“已请求停止当前运行；排队中的提交会在其后继续。”；`false` 时 `recordAbortNotAccepted` + notice“当前没有正在运行的对话。”；错误走 `sessionWriteError`；finally 清 `abortPending` 并 render。
- `startConnection` 增加 `current.sessionAbort = capabilities.features?.includes("session_abort") === true;`。
- 新增 `showNotice(message)` 供成功提示使用；`notice(error)` 保持错误路径。

**测试：**

1. `prompt-activity.test.mjs`：
   - 提交两次 → `outstandingCount == 2`。
   - accepted 一次 → 1；再 accepted → 0；再 accepted 仍 0。
   - not accepted → 0。
   - `canAbortPrompt(activity, true)` 在 count > 0 且未 pending 时为 true；writable=false 时为 false。

2. 浏览器用例（写进 `browser.test.mjs`，`{ skip: !browser }`）：
   - 在 `mockRuntime` 增加 `promptAbort` 选项：
     - capabilities 增加 `"prompt_async"`、`"session_abort"`。
     - `POST /api/v2/session/fixture-session/prompt_async` 返回 202 `{ session_id: "fixture-session", prompt_id: "run-1", message_id: "msg-1", status: "started", workspace_id: "fixture-workspace" }`。
     - `POST /api/v2/session/fixture-session/abort` 断言正文 `{}`，返回 200 `true`。
   - 用例：打开会话、输入并提交、等待 `#turns` 显示“已提交”且 `#abort-run` 可用、点击停止、等待 notice 包含“已请求停止当前运行”、断言 abort 请求被调用一次。
   - 运行：`CODEAGENT_TEST_CHROME=<chrome-path> node --test clients/web/tests/browser.test.mjs`；没有 Chromium 时记录 skipped。

- [ ] **Step 1: 写 prompt-activity 测试并确认失败**

Run: `node --test clients/web/tests/prompt-activity.test.mjs`
Expected: FAIL（模块不存在）。

- [ ] **Step 2: 实现 prompt-activity 模块并通过测试**

Run: `node --test clients/web/tests/prompt-activity.test.mjs`
Expected: PASS。

- [ ] **Step 3: 接入 index.html 与 main.mjs**

按上面的 UI 行为修改；不要动 v1 fallback 的 `submitTurn` 分支。

- [ ] **Step 4: 写浏览器用例**

按上面的 fixture 与断言实现；没有 Chrome 时测试 skipped，不视为失败。

- [ ] **Step 5: 运行 Web 测试**

Run: `node --test clients/web/tests/commands.test.mjs clients/web/tests/prompt-activity.test.mjs`
Expected: PASS。

---

### Task 8: 删除旧 wire 类型与旧模块

**Files:**
- Modify: `crates/core/wire/core-wire/src/requests/turn/native.rs`（删除原生 `PromptAsyncRequest`）
- Modify: `crates/core/wire/core-wire/src/responses/turn/native.rs`（删除 `PromptAsyncReceipt`）
- Modify: `crates/core/wire/core-wire/src/lib.rs:18-27`（删除重导出）
- Modify: `crates/core/bootstrap/src/models/http.rs:5-11`（删除重导出）
- Delete: `crates/core/bootstrap/src/prompt_async.rs`（若 Task 4 尚未删除）
- Delete: `crates/core/bootstrap/tests/unit/prompt_async/`

**验证：**

- `rg "PromptAsyncReceipt" crates clients` 必须只剩 v2 `AcceptedPromptResponse` 相关，不再有 `PromptAsyncReceipt`。
- `rg "core_wire::PromptAsyncRequest" crates` 必须无结果；v2 类型由 `core_wire::requests::prompt::PromptAsyncRequest` 使用。
- 运行 `cargo test -p core-wire -p core-bootstrap`，预期 PASS。

- [ ] **Step 1: 确认没有引用后删除**

Run: `rg -n "PromptAsyncReceipt|core_wire::PromptAsyncRequest" crates clients`
Expected: 只剩本次准备删除的定义/重导出；若有其他引用，先更新调用方。

- [ ] **Step 2: 删除并运行测试**

Run: `cargo test -p core-wire -p core-bootstrap`
Expected: PASS。

---

### Task 9: 同步 Loop 与 Runtime 设计文档

**Files:**
- Modify: `C:\Users\Guyi\Documents\doc\rust重构\agent-design\agent-runtime\agent-runtime-design-v1.3.md`（§4.1、§15.3.3）
- Modify: `C:\Users\Guyi\Documents\doc\rust重构\agent-design\agent-loop\agent-loop-design-v5.md`（§2）
- Modify: `docs/execution-and-scheduling/agent-runtime-design.md`（§4.1、§15.3.3）
- Modify: `docs/execution-and-scheduling/agent-loop-design.md`（§2）

**编辑内容：**

1. Runtime 文档 §4.1 的 `Prompt` 代码块加 `parts: Vec<PromptPart>`；字段表加：

```markdown
| `parts` | `Vec<PromptPart>` | v2 结构化片段，Runtime 与 Loop 只透传，不解析；`text` 由 text part 合并，非文本 part 不影响现有装配 |
```

2. §15.3.3 的属性表加同样一行。
3. Loop 文档 §2 的 `LoopInput` 代码块后加一段：

```markdown
`initial_input` 保留 Runtime 传入的 `Prompt` 正文与 `parts`。Loop 不解释非文本 part；Context Assembly 读取 `text`，需要结构化片段时从 `Prompt.parts` 读取。
```

4. 仓库内副本做同样的小节修改。

- [ ] **Step 1: 修改外部两份文档**

- [ ] **Step 2: 修改仓库内两份副本**

- [ ] **Step 3: 核对**

Run: `rg -n "parts|PromptPart" docs/execution-and-scheduling/agent-runtime-design.md docs/execution-and-scheduling/agent-loop-design.md`
Expected: 两处 `Prompt` 小节都能看到 `parts` 与透传说明。

---

### Task 10: 全量验证与清理审查

**Files:**
- 无新增；检查全部改动。

- [ ] **Step 1: 运行 Rust 测试**

Run: `cargo test -p core-contracts -p core-wire -p core-bootstrap -p codeagent-plugin-agent-runtime`
Expected: 全部 PASS。

- [ ] **Step 2: 运行 Web 测试**

Run: `node --test clients/web/tests/commands.test.mjs clients/web/tests/prompt-activity.test.mjs`
Expected: PASS。

- [ ] **Step 3: 运行布局与边界检查**

Run:
```text
python -B scripts/check_test_layout.py
python -B scripts/check_plugin_boundaries.py
```
Expected: 无输出或明确 PASS。

- [ ] **Step 4: 格式化与 lint**

Run:
```text
cargo fmt --all -- --check
cargo clippy -p core-contracts -p core-wire -p core-bootstrap -p codeagent-plugin-agent-runtime --all-targets -- -D warnings
```
Expected: 无错误；若有既有警告，先确认不是本次引入再记录。

- [ ] **Step 5: 清理审查**

Run: `git status --short; git diff --stat`
检查：
- 没有 `tmp/`、测试输出、临时脚本、备份。
- 没有残留的 `prompt_async.rs`、`prompt_async/` 测试目录、原生 `PromptAsyncReceipt`。
- 设计文档与计划文档保留。
- 外部文档修改不在 git 工作树内，交付说明单独列出。

- [ ] **Step 6: 交付**

把完整报告、验证证据和建议提交信息写入 `worktree_ready_for_review`，然后停止。