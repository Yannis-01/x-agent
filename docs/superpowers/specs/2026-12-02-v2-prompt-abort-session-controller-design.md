# V2 Prompt 提交与 Abort 传输层设计

日期：2026-12-02

## 1. 背景与问题

当前服务端只在 `/api/v1/sessions/{session_id}/promptAsync` 暴露 prompt 提交，请求体是 `{ prompt, request_id }`，回执是内部的 `PromptAsyncReceipt`。OpenAPI v2 契约已经定义了另一套公开表面：

- `POST /session/{sessionID}/prompt_async`：请求体是 `PromptAsyncRequest`（`parts` 等字段），成功返回 202 `AcceptedPromptResponse`。
- `POST /session/{sessionID}/abort`：无请求体，成功返回 200 `BooleanResponse`。

服务端尚未实现这两个 v2 路由；`AgentRuntime::abort(&SessionId)` 已有完整实现，但没有 HTTP 入口。Web 客户端把 `/api/v1` 写死在请求封装里，提交按钮仍调用 v1 prompt 路由，也没有停止运行的入口。

本次改动把公开传输面迁到 v2，并在 HTTP 边界与 Runtime 之间增加明确的 `SessionController` 应用层。Runtime 和 Loop 的取消语义不变；Runtime 新增接收结构化 `parts` 的能力，但只透传给 Loop，不解释非文本内容。

## 2. 目标与非目标

目标：

1. 删除 `/api/v1/sessions/{session_id}/promptAsync` 路由，在 `/api/v2/session/{session_id}/prompt_async` 实现 v2 契约。
2. 实现 `/api/v2/session/{session_id}/abort`，按契约返回布尔。
3. 新增 `SessionController`：吸收 v2 协议字段，只把 prompt（含 parts）和必要参数交给 Runtime；abort 也由它转发。
4. Runtime 的 `Prompt` 增加 `parts`，整份透传到 Loop；Loop 侧不新增业务解释。
5. Web 提交按钮改调 v2 prompt_async；输入区增加停止按钮，调用 abort。
6. 同步 Loop 与 Runtime 设计文档中 `Prompt` / 输入结构的描述。

非目标：

- 不实现 `session.prompt_status`、`session.preempt_cancel`。
- 不实现 `workspace`、`messageID` 之外的字段语义：`model`、`agent`、`noReply`、`tools`、`format`、`system`、`appendSystemPrompt`、`variant`、`accessMode`、`thinkingConfig`、`permissionMode`、`shellMode`、`queued`、`allowedTools`、`isMeta`、`isAutoWakeUp`、`inputType` 暂不处理。
- 不为图像、文件、子任务等非文本 part 做多模态装配，只保留在 `Prompt.parts` 中透传。
- 不改变 v1 Turn、持久执行、审批和事件投影的行为。
- 不删除 v1 OpenAPI 契约与已生成的 v1 SDK 方法；它们在本任务后不再对应服务端路由，属于后续的 API 退役工作。
- 不引入新的鉴权、限流或 CSRF 机制，复用现有写作用域与浏览器 CSRF 校验。

## 3. 方案选择

考虑过三种做法：

| 方案 | 内容 | 取舍 |
|---|---|---|
| A | 只把 v1 处理逻辑搬到 v2 路径，保留 `{ prompt, request_id }` 与 `PromptAsyncReceipt` | 改动最小，但与 v2 契约的 parts 请求和 `AcceptedPromptResponse` 继续不一致 |
| B | 对齐 v2 契约，并增加 `SessionController` 应用层 | 公开面与契约一致；协议字段被一层吸收，Runtime 保持干净；改动跨 contracts、bootstrap、web |
| C | B 之后再改写 v2 OpenAPI 契约与 SDK 生成链 | 一致性最高，但会把 SDK 生成、契约测试和 v1/v2 对齐一起拖进本任务 |

选定 B。`SessionController` 负责 v2 协议字段、会话可见性和错误映射；Runtime 只接收 `Prompt` 与必要的 `AgentOptions`。C 留作后续独立任务。

`SessionController` 放在 `crates/core/bootstrap/src/`，不放在插件 `v2/`：

- 它直接处理 v2 HTTP DTO（`core-wire` 的 parts 与 `AcceptedPromptResponse`），并依赖浏览器会话可见性检查，属于传输应用层。
- 插件保持协议无关：`agent-runtime` 不依赖 `core-wire`，只接收 `core-contracts` 的 `Prompt`。
- 如果未来需要让其他传输复用这套编排，再把 controller 的输入输出抽成 `core-contracts` / `core-services` 端口并迁入插件；本任务不预先抽象。

## 4. 组件与职责

```text
HTTP handler（bootstrap）
  -> SessionController（bootstrap 应用层）
       -> 会话可见性检查（SessionProjectionReader）
       -> v2 DTO -> Prompt / PromptPart
       -> Runtime::run_agent / Runtime::abort
       -> Runtime 回执 / AbortReceipt -> v2 DTO / bool
  -> axum Response
```

文件变化：

```text
crates/core/bootstrap/src/
  session_controller.rs        新增：SessionController、parts 映射、会话可见性、错误映射
  session_prompt_async.rs      新增：POST /api/v2/session/{session_id}/prompt_async
  session_abort.rs             新增：POST /api/v2/session/{session_id}/abort
  prompt_async.rs              删除（被上面两个模块替代）
crates/core/bootstrap/tests/unit/
  session_controller/tests.rs       新增：parts 映射与错误映射
  session_prompt_async/tests.rs     由 prompt_async/tests.rs 迁移并改写
  session_abort/tests.rs            新增
  tests.rs                          更新 mod 声明
```

`SessionController` 只持有 `&ServerState`，按请求构造，避免复制运行时句柄或引入第二份状态：

```rust
pub(crate) struct SessionController<'a> {
    server_state: &'a ServerState,
}

pub(crate) type ControllerResult<T> = Result<T, axum::response::Response>;

impl<'a> SessionController<'a> {
    pub(crate) fn new(server_state: &'a ServerState) -> Self;

    pub(crate) async fn submit_prompt(
        &self,
        request_identity: &RequestIdentity,
        session_id: &str,
        request_query: SessionPromptAsyncQuery,
        prompt_request: PromptAsyncRequest,
    ) -> ControllerResult<AcceptedPromptResponse>;

    pub(crate) async fn abort_active_run(
        &self,
        request_identity: &RequestIdentity,
        session_id: &str,
    ) -> ControllerResult<bool>;
}
```

handler 只负责 HTTP 提取与回执组装：

- `session_prompt_async::submit`：`State`、`Path`、`HeaderMap`、`Query<SessionPromptAsyncQuery>`、`WriteJson<PromptAsyncRequest>`；写作用域鉴权后交给 controller；成功返回 202 JSON。
- `session_abort::abort_active_run`：`State`、`Path`、`HeaderMap`；写作用域鉴权后交给 controller；成功返回 200 JSON 布尔。
- 鉴权失败统一复用现有 `permission_denied` problem；会话可见性、输入校验和 Runtime 错误映射集中在 controller。

## 5. 数据契约

### 5.1 `Prompt` 与 `PromptPart`

在 `crates/core/contracts/core-contracts/src/execution-and-scheduling/runtime.rs` 扩展：

```rust
pub struct Prompt {
    pub text: String,
    #[serde(default)]
    pub attachments: Vec<Attachment>,
    #[serde(default)]
    pub parts: Vec<PromptPart>,
}

pub enum PromptPart {
    Text {
        text: String,
    },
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

- `Prompt::text()` 保持现有行为，`parts` 为空。
- `text` 是 Loop 现有上下文装配读取的文本；`parts` 是完整协议片段，Runtime 和 Loop 只透传。
- `File` 的 `media_type` 对应 wire 的 `mime`；`source` 对应 wire 的 `source`；`Agent`/`Subtask` 的 `extras` 对应 wire 的 `additional_properties`。
- `attachments` 保持原样。file part 携带 URL 而不是字节，不能无损转换成 `Attachment`，因此 controller 不填 `attachments`。

v2 parts 到契约的映射：

| wire `PromptAsyncRequestPartsItem` | `PromptPart` | 对 `Prompt.text` 的贡献 |
|---|---|---|
| `Text { text }` | `Text { text }` | 按出现顺序收集，非空文本之间用 `"\n"` 连接 |
| `File { id, mime, filename, url, source }` | `File { id, media_type: mime, filename, url, source }` | 无 |
| `Agent { name, prompt, additional_properties }` | `Agent { name, prompt, extras }` | 无 |
| `Subtask { description, additional_properties }` | `Subtask { description, extras }` | 无 |

输入校验（controller 内纯函数 `prompt_from_parts`）：

- `parts` 为空：400 `validation`，`"prompt parts must not be empty"`。
- 没有任何非空 text part：400 `validation`，`"prompt text must not be empty"`。当前不实现非文本输入，先要求文本存在；非文本 part 仍会被保留和透传。
- 多个 text part 用 `"\n"` 合并后作为 `Prompt.text`；`parts` 保留原始顺序和内容。

### 5.2 prompt_async 回执映射

Runtime 返回 `RunAgentReceipt`，controller 转成 v2 `AcceptedPromptResponse`：

| Runtime 事实 | `AcceptedPromptResponse` 字段 |
|---|---|
| `session_id` | `session_id` |
| `RunDisposition::Started { run_id }` | `status = started`；`prompt_id = run_id`；`commandUuid = None` |
| `RunDisposition::Queued { position }` | `status = queued`；`prompt_id = ""`；`commandUuid = Some(submission_id)` |
| 请求的 `messageID` / 运行时 `submission_id` | `message_id`：`started` 时优先回显请求的 `messageID`，缺省用 `submission_id`；`queued` 时为空串（契约规定仅 started 返回） |
| 查询参数 `workspace` | `workspace_id`：有值则回显，否则 `"workspace-local"` |
| `instance_id`、`queue_position` | v2 响应没有对应字段，丢弃 |

`status = queued` 时 `prompt_id` 按契约留空；客户端用 `commandUuid` 作为队列条目凭据。`status = started` 时 `commandUuid` 省略。

`commandUuid` 使用 Runtime 的 `submission_id`：本实现的排队项就是实例的 `pending_inputs`，`submission_id` 是该队列项的唯一标识。将来实现 `preempt_cancel` 时以该字段对账；如果引入独立的队列条目凭据，再替换映射。

### 5.3 abort 映射

Runtime 的 `AbortReceipt.disposition` 映射为 200 JSON 布尔：

| 情况 | 返回 |
|---|---|
| `AbortDisposition::Accepted` | `true` |
| `AbortDisposition::AlreadyInterrupting` | `true`（幂等） |
| `AbortDisposition::NotRunning` | `false` |
| `AbortDisposition::StaleRun` | `false`（session 级 abort 不指定 RunId，正常路径不应出现） |
| `AgentError::NotFound`、`Disposed`、`Closing` | `false`（没有可中止的运行） |
| 其他 `AgentError` | 沿用 prompt 提交的 problem 映射 |

布尔语义：`true` 表示中止请求已被 Runtime 受理；不代表运行已经结束，最终结果仍由 LoopReport 结算。

## 6. HTTP 行为

路由：

```text
POST /api/v2/session/{session_id}/prompt_async   202 application/json
POST /api/v2/session/{session_id}/abort          200 application/json
```

- 删除 `/api/v1/sessions/{session_id}/promptAsync` 的注册；旧路径返回 404。
- prompt_async 保留 `DefaultBodyLimit::max(64 * 1024)`；abort 不解析正文，Web 仍发送 `{}` 以携带 CSRF 头。
- 两者都要求写作用域 Bearer 凭据；`Access` 中间件已把 POST 视为写请求，因此限流与 CSRF 规则自动生效。
- 会话 ID 必须非空且首尾无空白；否则 400。
- 会话不可见 404；恢复隔离 409 `session_recovery_required`；投影不可用 503。
- Runtime 错误继续使用现有映射：`InvalidInput` 400、`SessionNotFound`/`NotFound` 404、关闭/代次冲突 409、`QueueFull`/`InstanceLimit` 429、准备超时 504、其余 503。
- v2 请求没有 `request_id`，problem 响应不再携带 request_id。
- capabilities 增加 `session_abort`，保留 `prompt_async`；Web 用这两个 feature 决定是否启用 v2 提交与停止按钮。

## 7. 前端行为

### 7.1 API 客户端

`clients/web/api.mjs`：

- `#request` 增加 `apiVersion`（1 或 2），URL 前缀分别为 `/api/v1`、`/api/v2`；其他路径与方法保持现状。
- `submitPrompt(sessionId, promptText, signal)`：
  - 请求 `POST /api/v2/session/{id}/prompt_async`，正文 `{ parts: [{ type: "text", text: promptText }] }`。
  - 校验回执：`session_id` 与请求一致；`status` 为 `started` 或 `queued`；`prompt_id`、`message_id`、`workspace_id` 为字符串；`started` 时 `prompt_id` 非空；`queued` 时 `commandUuid` 为非空字符串。
  - 不再接收 `request_id` / `idempotency_key`，也不再走 `runCommand` 的请求标识重试逻辑。
- `abortSession(sessionId, signal)`：
  - 请求 `POST /api/v2/session/{id}/abort`，正文 `{}`。
  - 回执必须是布尔；否则抛“服务端返回了无效的中止结果。”

### 7.2 提交与停止按钮

`clients/web/index.html` 在输入区“提交 Turn”旁增加：

```html
<button id="abort-run" type="button" class="quiet" hidden>停止运行</button>
```

`clients/web/main.mjs`：

- 会话对象增加 `promptOutstandingCount: 0` 与 `abortPending: false`。
- 打开会话时重置两个标记。
- 提交成功（`status` 不限，`started` 和 `queued` 都算）后：`promptOutstandingCount += 1`；本地记录伪 Turn `turn_id = prompt_id || commandUuid`，状态 `Submitted`，以便保留现有列表展示；清空输入框。
- `renderLifecycle` 同时渲染停止按钮：`promptAsync && sessionAbort` 时可见；可写、未在停止中、且 `promptOutstandingCount > 0` 时才可用。
- 点击停止：置 `abortPending`；调用 `abortSession`。
  - 返回 `true`：`promptOutstandingCount = max(0, promptOutstandingCount - 1)`；notice 显示“已请求停止当前运行；排队中的提交会在其后继续。”。
  - 返回 `false`：`promptOutstandingCount = 0`；notice 显示“当前没有正在运行的对话。”。
  - 失败走 `sessionWriteError`，不改计数；最后重新渲染。
- v1 fallback（capabilities 无 `prompt_async`）继续使用现有 `submitTurn` 与 `command`，不受影响。

已确认的会话级语义：

- abort 按 `sessionId` 匹配，停止该会话当前正在运行的 Run；已排队的提交不会取消，当前 Run 收尾后 Runtime 会取下一个排队项并开始新的 Loop。
- 停止按钮会因 `queued` 提交也点亮，点击时仍只停当前 active run，而不是排队项。
- 跨客户端时同样按会话生效：如果本地计数已过期，而另一个客户端刚为同一会话启动了新 Run，点击停止会停掉那个 Run。这是当前 `session.abort` 契约的预期语义。

已知限制：v2 Run 目前不写入事件投影，前端无法观察自然完成。`promptOutstandingCount` 可能保持为正，直到用户点击停止并由服务端返回 `false`，或切换会话。这个限制在本任务内接受；后续可用 `session.prompt_status` 或事件投影收口。

## 8. Runtime 与 Loop 边界

- Runtime 不需要新的执行分支：`RunAgentRequest.prompt`、`LoopInput.prompt`、`ContextAssemblyInput.prompt`、`LoopContext::prompt()` 已经携带整份 `Prompt`。
- 默认 `ContextAssemblyDelegate` 继续读取 `prompt.text`；非文本 `parts` 不改变现有消息装配。扩展或后续装配器可以从 `ContextAssemblyInput.prompt.parts` 读取完整片段。
- `normalize_request` 的输入校验保持不变（仍要求 `prompt.text` 非空），由 controller 保证 text 存在且非空。
- Loop 的 Abort、取消令牌、`LoopReport` 语义不变；abort HTTP 只调用现有 `AgentRuntime::abort`。

## 9. 文档同步

需要同步以下文档：

- `C:\Users\Guyi\Documents\doc\rust重构\agent-design\agent-runtime\agent-runtime-design-v1.3.md`：§4.1 的 `Prompt` 结构与字段表、§15.3.3 的 `Prompt` 属性表；补充 `parts` 为透传字段、`text` 由 text part 合并。
- `C:\Users\Guyi\Documents\doc\rust重构\agent-design\agent-loop\agent-loop-design-v5.md`：§2 的 `LoopInput` 说明，注明 `initial_input` 保留 `Prompt.parts`，Loop 只透传、由 Context Assembly 读取文本。
- 仓库内的实现副本 `docs/execution-and-scheduling/agent-runtime-design.md` 与 `docs/execution-and-scheduling/agent-loop-design.md` 做同样的小节同步，避免实现文档滞后。

外部文档位于工作区之外，写入需要沙箱授权；若被拒绝，先完成仓库内改动并在交付说明中列出待同步内容，再请示授权。

## 10. 测试与验证

bootstrap：

- prompt_async：写鉴权 401；会话不可见 404；恢复隔离 409；空 parts 400；只有空白 text 400；未知字段 400；带空白的会话 ID 400；启动 Run 返回 202 且 `status=started`、`prompt_id` 非空；容量耗尽 429；旧 v1 路径 404。
- abort：写鉴权 401；会话不可见 404；无实例或空闲返回 200 `false`；活动 Run 返回 200 `true`，并验证 LoopReport 为 `Interrupted`、`SubmissionReport.abort_requested=true`；重复 abort 仍返回 `true`；排队继续——提交 A（started）和 B（queued）后 abort A，A 的 RunReport 为 `Interrupted`，B 随后执行并完成。
- controller：text/file/agent/subtask 四类 part 的映射；多 text part 用 `\n` 合并；parts 顺序保留；空 parts、空白 text 的错误分类。

契约与运行时：

- `core-contracts`：`Prompt` 的 `parts` 默认空、序列化往返。
- `codeagent-plugin-agent-runtime`：自定义 LoopFactory / ContextAssemblyDelegate 能读取到 `Prompt.parts`，证明 Runtime 到 Loop 的透传。

Web：

- `clients/web/tests/commands.test.mjs`：submitPrompt 使用 v2 路径与 parts 正文；回执校验；abortSession 返回布尔并校验非布尔；旧的 v1 路径断言移除。
- 如果环境提供 Chromium 与测试服务，再补一条浏览器用例覆盖“提交后停止”的完整交互；没有环境时以 API 单测和 bootstrap 集成测试为准，并在交付说明中记录未跑项。

命令（按影响范围）：

- `cargo test -p core-bootstrap`
- `cargo test -p core-contracts`
- `cargo test -p core-wire`
- `cargo test -p codeagent-plugin-agent-runtime`
- `node --test clients/web/tests/commands.test.mjs`
- `python -B scripts/check_test_layout.py`
- `python -B scripts/check_plugin_boundaries.py`
- `cargo fmt --all -- --check`
- 受影响 crate 的 `cargo clippy`

## 11. 清理

- 删除 `crates/core/bootstrap/src/prompt_async.rs` 与其测试目录；新测试目录随模块命名迁移。
- 删除 v1 路由注册。
- 若 `core-wire` 的 `PromptAsyncReceipt` 与原生 `PromptAsyncRequest` 在迁移后没有其他引用，删除这两个类型及其 crate 根重导出；删除前全仓确认引用。
- 不保留临时脚本、测试输出或快照。设计文档本身保留在 `docs/superpowers/specs/`。
- 清理后运行 `check_test_layout.py` 与受影响的 crate 测试。

## 12. 留给实现者的决定

- `session_controller.rs` 内部 helper 的拆分与命名（鉴权、problem、session 检查、parts 映射），只要保持单一职责。
- 浏览器 E2E 用例是否落地，取决于本机 Chromium 与测试服务是否可用。
- 透传测试使用哪种自定义 LoopFactory/ContextAssembly 装配，复用现有测试夹具即可。
- `message_id` 是否由前端生成并通过 `messageID` 传入；不传时 controller 在 `started` 回执中使用 `submission_id`，`queued` 回执保持空串。