# 上下文 LLM 接口与自动压缩修复详细设计

## Context

状态：五个问题的根因已按源码逐项定位（见 [proposal.md](proposal.md)），本文给出修复口径与测试设计。阅读顺序：D1～D8 看行为口径，文件结构表看改动位置，Test Design 看测试期望值。

### 横切约定

策略: 自主设计
参考源: 现有模块文档与设计稿（`context-prompt-optimize` 的 AR-PO-01/04/07、`context-prompt-suggestion` 的 AR-PSG-03）为对照依据；本次修复的取值以本会话联调反馈为准。

- 只改 `crates/core/plugins/context-management/session-management` 内的文件；契约 crate、wire DTO、HTTP 路由、模型运行时、bootstrap 不改。
- 日志只记长度、耗时、计数与分类，不记提示词、转录、模型回复与配置值（`AGENTS.md` 的日志规则）。
- 测试放在 crate 的 `tests/`，单元测试经源模块的 `#[cfg(test)] #[path]` 入口挂载；只新增工作区内契约 crate `model-providers-contracts` 一个依赖。
- 数值字面量带类型后缀；`usize` 运算用 `saturating_*`；生产代码不新增 `unwrap`/`expect`。
- optimize 的终判上限仍是 `maxOutputChars`（AR-PO-04 不变）；本次只让「告诉模型的上限」与「输出预算」不超过它。

### 知识路由

tags: [string, logging]
routed_skills: []

本次不涉及异步运行时、并发原语或新依赖，无 rust-* 技能需要路由。PB-A / PB-C 不可用：依据本地源码设计。

## Goals / Non-Goals

目标：optimize 的长度提示、输出预算与终判口径一致，超限时有一次带约束的重试，改写调用尽量不把输出预算花在思考上；中文建议不再被 `too_few_words` 误杀；recap 的轮次计入用户输入且不足时可从日志定位；自动压缩流程被丢弃后在途标记复位；摘要模型调用全程有日志，响应被传输层截断时不做无用的重发；转录行编码不随 `serde_json` 的特性统一改变键序。

边界：不改 recap 的 5 轮阈值；不改 `promptOptimizer.timeoutMs` 的默认值 30000；不改压缩摘要的提示词、转录截断（180000 字节）与 300 s 调用上限；不调整模型运行时对流式响应的 1 MiB 累计上限（不在本领域改动范围内）；不新增 SSE 进度事件（wire 契约无对应字段）。

## Decisions

### 文件结构

路径缩写仅用于本表：S=`crates/core/plugins/context-management/session-management`。除测试文件外均为现有文件。

| 文件 | 职责 | 依据 | 归属任务 |
|---|---|---|---|
| S/src/codeagent/context_prompt_optimize/context_prompt_optimize.rs | 上限对齐、超限重试、模块文档同步 | D1、D2 | 1.1、1.2 |
| S/src/codeagent/context_prompt_optimize/context_prompt_optimize.rs | 上限对齐、超限重试、思考控制逐级尝试、模块文档同步 | D1、D2、D3 | 1.2、2.2、3.5 |
| S/src/codeagent/context_prompt_optimize/config.rs | `DEFAULT_TIMEOUT_MS` 保持 30000 | D3 | 2.2 |
| S/tests/unit/codeagent/context_prompt_optimize/tests.rs | optimize 用例 | Test Design T1～T5、T15 | 1.1、1.2、2.1 |
| S/tests/support/fake_model.rs | `Reply::Then`（先长后短的回复脚本）、`Reply::Reject`（先拒绝后回复）、记录调用时的思考开关与推理强度 | D2、D3 | 1.1、2.1、3.5 |
| S/src/codeagent/context_prompt_suggestion/filter.rs | 词数、白名单、句末标点 | D4 | 1.3、1.4 |
| S/tests/unit/codeagent/context_prompt_suggestion/tests.rs | suggestion 用例 | Test Design T6～T12 | 1.3、1.4 |
| S/src/codeagent/compact_auto/state.rs | `InFlightCompaction` 守卫 | D5 | 1.5、1.6 |
| S/src/codeagent/compact_auto/compact_auto.rs | 守卫接入 `start_compaction`、轮次等待起止日志 | D5、D9 | 1.6、3.4 |
| S/tests/unit/codeagent/compact_auto/tests.rs | 守卫用例 | Test Design T13、T14 | 1.5、1.6 |
| S/src/codeagent/compact_llm/compact_llm.rs | 摘要模型调用日志、流中断的错误映射、摘要失败后不等待轨迹 | D6、D8、D9 | 1.6、2.4、3.3 |
| S/src/codeagent/context_recap/context_recap.rs | 轮次口径、轮次不足的诊断日志 | D7 | 1.7、2.3 |
| S/tests/unit/codeagent/compact_llm/tests.rs | 流中断映射与不重发、摘要失败不等待轨迹 | Test Design T16、T17、T23 | 2.4、3.2 |
| S/tests/unit/codeagent/context_recap/tests.rs | 轮次门控用例 | Test Design T18～T22 | 2.3 |
| S/tests/context_llm_http_blackbox.rs | recap 端点的轮次不足用例 | D7 | 2.3 |
| S/Cargo.toml、根 Cargo.lock | 依赖 `model-providers-contracts` | D3 | 2.2 |

### D1. optimize 的上限对齐

现状：分档上限 `tier = get_max_output_length(输入去前缀后的字符数, 3000)` 既写进提示词（`长度限制：{n} characters`），也作为 `remaining_tokens` 传给模型（内核兼容路径把它折算为 `max_tokens`，再与模型输出上限取小）；终判用 `config.max_output_chars`。配置值小于分档值时，模型被告知的上限高于实际判定的上限。

决定：`output_limit = tier.min(config.max_output_chars)`，提示词与 `remaining_tokens` 都用 `output_limit`；终判仍用 `config.max_output_chars`。默认配置（3000）下 `output_limit == tier`，行为不变。

### D2. optimize 超限重试一次

现状：终判超限直接返回 `OutputTooLong`。

决定：第一次终判超限时记 warn `prompt_optimize_retrying`（`input_chars`、`output_chars`、`max_output_chars`），用同一份输入、同一 `output_limit` 再调用一次模型，提示词的 `<output_constraints>` 末尾追加三行约束：

```
- 上一次改写共 {previous_chars} characters，超过了 {max_output_chars} characters 的上限。
- 这次必须严格控制在 {max_output_chars} characters 以内：只保留用户的核心意图，删去细节和重复。
```

第二次仍超限则按原路径记 `prompt_optimize_failed`（`reason = length_exceeded`）并返回 `OutputTooLong { original }`。模型调用失败（网络、超时、空响应）不重试，保持单次尝试。`prompt_optimize_started` 只在第一次调用前记录一次。

### D3. optimize 的思考控制逐级尝试，默认时限不变

`timeoutMs` 默认值保持设计稿的 30000（第一版曾改成 120000，按评审意见撤回）。改写调用只要一段直出的短文本，思考内容会占用输出预算与这 30 s；Small 角色未配置时回落到主模型，问题更明显。因此改写调用在 `RequestOverrides` 的作用域内带上思考控制，内核兼容路径在编码请求时读取该作用域。

控制按「关闭思考 → 最低推理强度 → 不控制」逐级尝试（`ThinkingControl`）：第一次带 `thinking: Some(ThinkingConfig::Disabled)`（openai-chat 协议的请求体带 `thinking: {type: disabled}`）；模型调用以 `Validation` 失败时换下一种——`reasoning_effort: Some("low")`（请求体带 `thinking: {type: enabled}` 与 `reasoning_effort: low`）；仍被拒绝则不带任何控制重发。被拒绝的请求在模型生成之前就返回，不占用输出预算与时限。其他失败分类（限流、不可用、超时等）不因此重试，保持单次尝试。

依据（真实模型，`zhipu/glm-5.4`）：网关对 `thinking.type = disabled` 返回 HTTP 400（错误码 1210，「该模型始终思考，不支持关闭思考；请使用 low、high 或 max」），只带 `thinking: {type: disabled}` 的第一版会让 optimize 直接失败；`thinking: {type: enabled}` 加 `reasoning_effort: low` 返回 200。作用域只包住每一次 `provider.complete`，会话里其他模型调用的思考设置不变。

### D4. suggestion 的词数与句末标点

词数 `count_words(text)`：按空白分段；每段里中日韩表意文字（平假名、片假名、统一表意文字及扩展、谚文、兼容区）每 2 个计 1 词（向上取整），非中日韩的字母数字连续段每段计 1 词；两者都为 0 的段计 1 词（保持纯标点段的原口径）。英文文本的计数与原来的空白切分完全一致。

`too_few_words` 的白名单补充中文等价词 `ALLOWED_SINGLE_WORDS_CJK`（继续、好的、好、是的、对、可以、行、提交、推送、部署、停止、退出、检查、开始），与英文白名单同一位置判定；斜杠命令豁免不变。

多句判定在原有 `[.!?]\s+[A-Z]` 之外，增加中文句末标点 `。！？`：其后（可跨空白）紧跟任意非标点字符即视为新句。

### D5. 自动压缩在途守卫

现状：`begin_attempt` 置 `compacting = true`，只有 `record_outcome → apply_tracking` 或 compact 服务缺席分支会复位；压缩 future 在登记结果前被丢弃（运行取消使生命周期回调被中断）时标记永久保留，之后同一会话的 `begin_compaction` 一直返回 `false`，自动压缩被静默跳过。

决定：`InFlightCompaction` 守卫在 `start_compaction` 入口创建，持有 `sessions` 与 `session_id`，`Drop` 时若会话状态仍在则调用 `end_compaction()`。`apply_tracking` 的复位保留，`end_compaction` 幂等；会话已被 `session.closed` 清理时不重建状态。

### D6. 摘要模型调用日志

`RuntimeSummaryClient::summarize` 在发出调用前记 info `compact_llm_model_call_started`（`session_id`、`system_chars`、`transcript_chars`）；收到第一个分块时记 debug `compact_llm_model_first_chunk`（`elapsed_ms`）；终态时记 info `compact_llm_model_call_finished`（`elapsed_ms`、`first_chunk_ms`、`text_chars`）或 warn `compact_llm_model_call_failed`（`elapsed_ms`、`first_chunk_ms`、`category`）。

### D7. recap 轮次口径与诊断

门控的轮次改为 `count_recap_turns(messages) = count_llm_turns(messages) + count_user_turns(messages)`，阈值常量改名为 `MIN_TURNS_FOR_RECAP`，数值仍是 5。`count_user_turns` 统计用户发起的对话或命令消息（沿用窗口构建的 `is_turn_start`：user 角色且种类为 `Conversation` 或 `Command`），每条计一轮；附件、钩子结果与压缩、回退边界不计。用户已发送但模型尚未回复的消息同样计入。

依据：只数模型回复时，一次回复会被拆成多条消息、工具调用多的会话要聊很多轮才够 5；而用户每发一条消息本身就是一轮对话。

轮次不足时先记 debug `recap_insufficient_turns`（`session_id`、`turns`、`llm_turns`、`user_turns`、`messages`、`required_turns = 5`），再返回 `NoTurn`。

### D8. 摘要流被截断时不按提示词过长重发

现状：模型调用以 `ResourceExhausted` 结束时一律映射为 `PromptTooLong`，引擎随即裁剪提示词重发，最多共三次。

依据：提示词是否过长在模型开始回答之前就会被拒绝；已经开始输出之后的 `ResourceExhausted` 是响应体超过模型运行时的累计字节上限（流式响应 1 MiB）被截断，与提示词长度无关，裁剪重发只会重复同样的失败。

决定：`RuntimeSummaryClient::summarize` 只在终态分块之前收到过其他分块时，把 `ResourceExhausted` 映射为 `CompactError::Engine("summary response exceeded the model transport byte limit")`；引擎对 `Engine` 错误不做提示词过长恢复，压缩以该错误结束。其他情况（尚未收到任何分块就以 `ResourceExhausted` 结束，或任何其他分类）映射不变。

这不会让被截断的摘要成功；摘要要能完成，需要模型运行时放宽流式响应的累计上限。

复现结论（真实模型，`zhipu/glm-5.4`）：126 条消息的会话上，默认摘要的调用在首块之后 48 s 被截断（`ResourceExhausted`），压缩 50.4 s 后失败；要求摘要不超过 300 字时 20.6 s 成功。直接请求网关得到的同类响应为 1.48 MiB、7884 个分块，厂商正常收尾，说明截断发生在本机传输层的累计上限，而不是上下文长度。

### D9. 摘要失败后不等待轨迹调用

现状：pass 1（第 1～11 节）与 pass 2（第 12 节轨迹）用 `join` 并发。pass 1 失败后第 12 节无从附着，但引擎仍等 pass 2 返回才向调用方报告失败；轨迹调用慢或挂起时，日志里已经出现 `compact_llm_model_call_failed`，`compaction.ended` 却要等到轨迹调用超时（最长 300 s）才出现。

决定：两路改为 `select`。pass 1 先结束且失败时立即返回它的错误并丢弃轨迹调用的 future（其模型请求随 future 一起取消）；pass 1 成功时照旧等待轨迹调用，轨迹先结束时照旧等待摘要。新增 `compact_llm_trace_finished`（`elapsed_ms`、`has_trace`）与 `compact_llm_trace_abandoned`（`waited_ms`）两条日志。

配套可观测性：compact-auto 在开始等待压缩时记 `compact_auto_turn_waiting`（`tokens`），结束时记 `compact_auto_turn_resumed`（`waited_ms`、`succeeded`），把「轮次开始卡了多久」与 compact 主流程、模型调用的耗时对应起来。

### D10. 转录行编码显式排序

现状：`encode_line` 先写 `type`、`subtype`、`uuid`、`timestamp`，其余键按 `serde_json::Map` 自身的顺序写出。工作区里其他 crate 启用 `serde_json/preserve_order` 后，映射保持插入顺序，同一行在不同构建下的键序不同，既有用例「其余键按键名排序」失败。

决定：其余顶层键与嵌套对象的键都按键名显式排序（`SortedValue`），数组保持元素顺序，顶层非对象条目原样写出。落盘行格式不再随特性统一变化；读取方按键取值，不受影响。

## Test Design

期望值均为字面量，在写测试前锁定。`S` 同文件结构表。

| 编号 | 用例 | 输入 | 期望 |
|---|---|---|---|
| T1 | 配置上限低于分档 | `max_output_chars = 500`，输入 600 个 `a`（分档 900） | 提示词含「长度限制：500 characters。」；`remaining_tokens == 500` |
| T2 | 默认配置不改变分档 | 默认配置，输入「fix the login flow」（19 字符） | 提示词含「长度限制：800 characters。」；`remaining_tokens == 800` |
| T3 | 超限重试成功 | 第一次回复 3001 个 `x`，第二次回复「Fix login.」 | `Ok("Fix login.")`；调用 2 次；第 2 次提示词含「上一次改写」与「3000 characters」，第 1 次不含「上一次改写」 |
| T4 | 重试仍超限 | 两次都回复 3001 个 `x` | `Err(OutputTooLong { original: "fix the login flow" })`；调用 2 次 |
| T5 | 默认时限 | `PromptOptimizerConfig::default()` | `timeout_ms == 30_000` |
| T6 | 中文整句 | `should_filter_suggestion("继续修复登录问题")` | `None`；端到端 `Reply::Text("继续修复登录问题")` 返回建议文本 |
| T7 | 白名单外的中文单词 | `should_filter_suggestion("修复")` | `Some(TooFewWords)` |
| T8 | 白名单内的中文单词 | `should_filter_suggestion("继续")` | `None` |
| T9 | 混排 | `should_filter_suggestion("修复login问题")` | `None` |
| T10 | 词数上限边界 | 24 字「请帮我把这个函数改成异步实现并且补上单元测试用例」、25 字同句加「吧」 | 24 字 `None`；25 字 `Some(TooManyWords)` |
| T11 | 中文句末标点 | 「打开文件。然后保存」 | `Some(MultipleSentences)` |
| T12 | 中文逗号不是句末 | 「打开文件，然后保存」 | `None` |
| T13 | 守卫释放 | `compacting = true` 后创建并丢弃守卫 | `compacting == false`；再次 `begin_compaction()` 返回 `true` |
| T14 | 会话已清理 | 守卫释放前从映射移除会话 | 映射不含该会话 |
| T15 | 改写关闭思考 | 默认配置，输入「fix the login flow」 | 模型调用时的思考开关为 `Some(false)` |
| T16 | 流中断的映射 | `stream_failure(category, response_started)` | `(ResourceExhausted, true)` 为 `Engine("summary response exceeded the model transport byte limit")`；`(ResourceExhausted, false)` 为 `PromptTooLong`；`(Timeout, true)` 为 `Engine("summary model call failed: Timeout")` |
| T17 | 流中断不重发 | 假客户端第一次返回 T16 的 `Engine` 错误 | 返回该错误；摘要提示词只发出 1 次 |
| T23 | 摘要失败不等待轨迹 | 摘要与轨迹调用都先挂起；先放行摘要并返回 `Engine("boom")`，轨迹调用保持挂起 | 压缩在 5 s 内以 `Engine("boom")` 结束；轨迹调用已发出 1 次 |
| T24 | 思考控制退到最低推理强度 | 假模型第一次以 `Validation` 失败、第二次回复「Clearer rewrite.」 | 返回「Clearer rewrite.」；调用 2 次，第 1 次思考开关为 `Some(false)`，第 2 次思考开关为 `None`、推理强度为 `Some("low")` |
| T25 | 思考控制全部被拒 | 假模型前两次以 `Validation` 失败、第三次回复 | 调用 3 次，第 3 次思考开关与推理强度都是 `None` |
| T26 | 其他失败不换控制重试 | 假模型第一次以 `RateLimited` 失败 | 返回 `model call failed: RateLimited`；只调用 1 次 |
| T27 | 转录行键序 | 顶层与嵌套对象键乱序输入 | 顶层先写四个引导键，其余键与嵌套对象键按键名排序（既有用例） |
| T18 | 用户输入计入轮次 | 3 组「用户问 / 助手答」 | `count_recap_turns == 6`；返回「回顾」，模型调用 1 次 |
| T19 | 轮次不足 | 2 组「用户问 / 助手答」 | `count_recap_turns == 4`；返回 `NoTurn`，不调用模型 |
| T20 | 未回复的用户输入 | 2 组对话再加 1 条用户消息 | `count_recap_turns == 5`；返回「回顾」，模型调用 1 次 |
| T21 | 重复与错误回复不计数 | 1 组对话，另有 2 条同 ID 的重复回复与 1 条 API 错误消息 | `count_llm_turns == 1`；`count_recap_turns == 2`；返回 `NoTurn` |
| T22 | 附件与边界不计数 | 2 组对话，另有 2 条 user 角色的附件与 1 条压缩边界 | `count_recap_turns == 4`；返回 `NoTurn`，不调用模型 |
