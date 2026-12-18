## Context

`POST /api/v2/session/{session_id}/prompt_async` 的 `model` 目前只映射进本次 Run 的实例配置
（`AgentOptions::presenter.model`），不写会话元数据；而分叉的选模继承只认会话元数据
（`model_selection/current_model`）。客户端按「每轮带模型」使用（TUI 的 `/model` 是客户端内存
里的单轮覆盖，桌面端每轮都带 `modelId`），Core 里的会话选模因此一直停在创建时的默认值。

同时分叉端点的响应投影与会话查询不一致：`GET /session/{id}` 会派发 `post/session/get`
waterfall，由各领域补齐字段（含顶层 `model`），分叉端点只做 `session_json`。

## Goals / Non-Goals

**Goals**

- `prompt_async` 显式给出的模型在受理后写回会话选模，后续 Turn、分叉与子会话都继承它。
- 分叉响应与会话查询响应使用同一条投影链路（含顶层 `model`）。
- 用黑盒证明：带模型发一次输入之后，分叉会话**真实出站推理请求**用的是该模型。

**Non-Goals**

- 不改变「显式单轮模型只作用于本次 Run」的推理语义：本次 Run 仍按请求模型执行，写回只影响
  之后的 Turn。
- 不改分叉业务（clone / branch / 不落盘、锚点、父子登记）、`created` 参数与 session-meta 继承规则。
- 不新增契约字段，不改 `core-wire`。
- 不把写回当成显式切模：不触发个人偏好 / 项目模型配置同步（那是 `PATCH /session/{id}` 的语义）。

## Decisions

### D1：在 `prompt_async` 受理之后写回，而不是受理之前

会话由 Runtime 按需创建，受理前会话可能还不存在，写会话元数据会报 `SessionNotFound`。受理返回
后会话已经在会话服务里，`TranscriptModelWriter::set` 写出的 `MetadataChanged` 才能落到目标会话。
受理失败（`run_agent` 返回错误）时没有可写的会话事实，也不写。

### D2：用 `TranscriptModelWriter::set`，不用 `TranscriptModelSelector::update_session`

`update_session` 是「用户显式切模」的语义：除会话选模外还会同步个人偏好与项目本地配置
（`model_sync`）。prompt 携带的模型是这一轮请求的参数，不应每轮重写这些配置。`TranscriptModelWriter::set`
与会话创建时的选模写入同一条链路（`model_selection/current_model` 事实），幂等：已经是同一模型
时不重复写。

### D3：只写请求显式给出的模型

- `agent` 定义里解析出的模型不写：它是实例配置补全，不是用户对会话的选择。
- 不带 `model` 的请求不写：保持会话现有选择，避免每轮把默认值刷回会话。
- 空 `modelID` 不写。

### D4：写失败不回滚已受理的输入

输入已经受理，本次 Run 已经按显式模型执行；写回失败只是少了一条会话事实，下次显式模型会再写。
记录稳定事件名的告警（`prompt_model_selection_not_persisted`），不改变 202 回执。

### D5：分叉响应复用会话查询的 waterfall

把 `dispatch_info_get_waterfall` 从 `session_http` 提到共享的 `session_view`：会话查询与分叉响应
只有一处派发实现，领域插件不会因为端点不同而看到不同字段。派发失败按既有约定记 warn 并返回
原始投影，分叉结果不因只读补齐失败而失败。

## Flow

```text
POST /session/{id}/prompt_async { model: second/model-b }
  → 受理（Runtime 建会话、接收输入）→ 202
  → TranscriptModelWriter::set(id, second/model-b)   # 新增：会话选模事实
POST /session/{id}/fork
  → clone + 登记 + created → session-meta 继承 current_model
  → get_session → session_json → post/session/get waterfall   # 新增：响应带 model
POST /session/{child}/prompt_async（不带 model）
  → Runtime 按会话选模解析 → 出站请求 model=model-b / key-b
```

## Risks / Trade-offs

- **每轮带模型的客户端会多写一次会话事实**：选模写入幂等（同一模型不重写），且 `session-meta`
  本身按会话写锁串行；代价是一条元数据读写，换取分叉与后续 Turn 的可继承性。
- **排队输入同样写回**：受理即写，按请求先后最后一个显式模型生效；每个 Run 仍按自己的显式模型
  执行，不受写回影响。
- **分叉响应触发一次只读领域补齐**：最重的是生态兼容 sidecar hook 与用量求和（读一次会话消息），
  与会话查询端点同价，分叉是低频操作。
- **选模服务缺席时跳过写回**：与会话创建路径一致（创建时没有写者就不写），只记 debug 日志。

## Verification

- `crates/core/plugins/session-controller/tests/plugin.rs`：写入替身记录调用——带模型写回会话选模、
  不带模型不写、写失败仍返回 202；本次 Run 的 `presenter.model` 与请求一致。
- `crates/core/bootstrap/tests/integration/model_catalog.rs`：
  - `prompt_model_is_persisted_and_inherited_by_the_fork`：带 `second/model-b` 发 `prompt_async`，
    会话详情与分叉响应都读到 `model-b`。
  - `fork_request_uses_the_model_inherited_at_the_cut`：真实回环模型接入上观察出站请求——
    锚点分叉会话用 `model-b` / `key-b`，普通新会话对照用默认 `model-a` / `key-a`。
- `tests/integration/codeagent_session_fork_http.rs`：假 `SessionInfoGetEvent` 订阅方注入的字段
  在 v1/v2 分叉响应中可见且与该会话 `GET` 一致；无订阅方时不新增字段。
- `model_catalog` 既有用例补断言：分叉响应顶层 `model` 等于按锚点继承的选模。
- `cargo test -p codeagent-plugin-session-controller`、`cargo test -p codeagent-plugin-session-management`、
  `cargo test -p core-bootstrap --test integration model_catalog`、`cargo check --workspace --all-targets --locked`、
  `cargo fmt --check`、`cargo clippy --all-targets`、`cargo doc --no-deps`、
  `python -B scripts/check_test_layout.py`、`python -B scripts/check_plugin_boundaries.py`。
