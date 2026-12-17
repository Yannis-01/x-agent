## Why

两个缺陷叠在一起，让「A 会话选模后 fork，新会话仍是默认模型」既丢事实也丢展示：

1. **`prompt_async` 显式给的模型没有写回会话选模**。请求里的 `model` 只进了本次 Run 的实例配置
   （`AgentOptions::presenter.model`，就是随 prompt 携带的单轮模型），会话元数据
   `model_selection/current_model` 一直是创建时的默认值。客户端按「每轮带模型」使用（TUI 的
   `/model` 就是客户端内存里的单轮覆盖），Core 里该会话从未记录过用户的选择，分叉自然没有可
   继承的值，下一轮不带模型的输入也回到默认模型。
2. **分叉响应没有走会话投影链路**。`GET /session/{session_id}` 在返回前派发
   `post/session/get` waterfall，由各领域补齐自己负责的字段（会话元数据字段、累计用量，以及
   最关键的顶层 `model`）；分叉端点只调 `session_json`，所以即使会话元数据里有选模，分叉响应
   也不带它，客户端把新会话显示成默认模型。

服务端的分叉继承本身是正确的：`session-meta` 在分叉创建时补齐目标会话缺失的键，按锚点截断时
继承锚点处的选模。缺的是「把 prompt 模型持久化」与「把已有选模投影进分叉响应」这两段。

## What Changes

- `prompt_async` 在 Runtime 受理成功后，把**请求显式给出的模型**写回会话选模
  （`TranscriptModelWriter::set`，与会话创建时的选模写入同一口径）：后续不带模型的 Turn、
  分叉与子会话都按会话选模继承。写失败只记录告警，不回滚已经受理的输入；不带 `model` 的请求
  不触碰会话选模；`agent` 定义里补的模型不写回。
- 分叉端点（`/api/v1|v2/session/{session_id}/fork`）对 `session_json` 的结果派发与会话查询
  相同的 `post/session/get` waterfall：分叉响应带上领域补齐字段，尤其是顶层 `model`。
- 把 waterfall 派发从 `session_http` 子模块提取到共享的会话投影模块
  （`plugin::codeagent::session_view`），查询与分叉只有一处实现。
- 不改变：分叉业务（检索源会话、克隆 / 基线、锚点、不落盘形态）、`created` 参数与 session-meta
  继承规则、契约与传输类型；显式单轮模型仍然只作用于本次 Run。

## Capabilities

### New Capabilities

- `session-model-prompt-persist`: `prompt_async` 带的模型写回会话选模，供后续 Turn 与分叉继承。
- `session-fork-response`: 分叉端点的响应与会话查询端点使用同一条投影链路，领域补齐字段（含选模）在分叉响应里同样可见。

### Modified Capabilities

（无。）

## Impact

- `crates/core/plugins/session-controller/src/api/prompt_async.rs`：受理后写回会话选模；
  `crates/core/plugins/session-controller/tests/plugin.rs` 补选模写入替身与用例。
- 本仓 `crates/core/plugins/context-management/session-management/`：
  `src/plugin/codeagent/session_view.rs`（共享 waterfall 派发）、
  `src/plugin/codeagent/session.rs`（session_http 改用共享派发）、
  `src/plugin/codeagent/session_fork.rs`（把根上下文传给端点）、
  `src/plugin/codeagent/session_fork_http.rs`（响应派发 waterfall）；测试
  `tests/integration/codeagent_session_fork_http.rs`。
- 黑盒验证在 `crates/core/bootstrap/tests/integration/model_catalog.rs`：
  `prompt_model_is_persisted_and_inherited_by_the_fork`（prompt 模型写回 + 分叉响应与继承）、
  `fork_request_uses_the_model_inherited_at_the_cut`（真实出站请求用锚点处继承的选模）。
- 契约：不改契约仓，也不改仓内 `crates/core/contracts/`。`prompt_async` 的 `model` 字段本来
  就是请求契约的一部分，本次只是把它的会话后果补齐。
- 兼容性：带模型的请求在受理后多写一条 `MetadataChanged`（幂等：已是同一模型时不重写）；不带
  模型的请求行为不变；分叉响应只增字段。选模服务缺席时跳过写回（与会话创建路径一致）。
