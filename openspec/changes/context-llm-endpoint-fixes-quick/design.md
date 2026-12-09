# 上下文 LLM 接口与自动压缩修复详细设计

## Context

状态：五个问题的根因已按源码逐项定位（见 [proposal.md](proposal.md)），本文给出修复口径与测试设计，Rust 代码尚未修改。阅读顺序：D1～D5 看行为口径，文件结构表看改动位置，Test Design 看测试期望值。

### 横切约定

策略: 自主设计
参考源: 现有模块文档与设计稿（`context-prompt-optimize` 的 AR-PO-01/04/07、`context-prompt-suggestion` 的 AR-PSG-03）为对照依据；本次修复的取值以本会话联调反馈为准。

- 只改 `crates/core/plugins/context-management/session-management` 内的文件；契约 crate、wire DTO、HTTP 路由、模型运行时、bootstrap 不改。
- 日志只记长度、耗时、计数与分类，不记提示词、转录、模型回复与配置值（`AGENTS.md` 的日志规则）。
- 测试放在 crate 的 `tests/`，单元测试经源模块的 `#[cfg(test)] #[path]` 入口挂载；不新增依赖。
- 数值字面量带类型后缀；`usize` 运算用 `saturating_*`；生产代码不新增 `unwrap`/`expect`。
- optimize 的终判上限仍是 `maxOutputChars`（AR-PO-04 不变）；本次只让「告诉模型的上限」与「输出预算」不超过它。

### 知识路由

tags: [string, logging]
routed_skills: []

本次不涉及异步运行时、并发原语或新依赖，无 rust-* 技能需要路由。PB-A / PB-C 不可用：依据本地源码设计。

## Goals / Non-Goals

目标：optimize 的长度提示、输出预算与终判口径一致，超限时有一次带约束的重试，默认时限覆盖主模型回落场景；中文建议不再被 `too_few_words` 误杀；recap 轮次不足可从日志定位；自动压缩流程被丢弃后在途标记复位；摘要模型调用全程有日志。

边界：不改 recap 的 5 轮阈值（设计稿硬编码）；不改压缩摘要的提示词、转录截断（180000 字节）与 300 s 调用上限；不为 optimize 关闭模型思考（需要引入 `model-providers-contracts` 依赖，留作后续）；不新增 SSE 进度事件（wire 契约无对应字段）。

## Decisions

### 文件结构

路径缩写仅用于本表：S=`crates/core/plugins/context-management/session-management`。除测试文件外均为现有文件。

| 文件 | 职责 | 依据 | 归属任务 |
|---|---|---|---|
| S/src/codeagent/context_prompt_optimize/context_prompt_optimize.rs | 上限对齐、超限重试、模块文档同步 | D1、D2 | 1.1、1.2 |
| S/src/codeagent/context_prompt_optimize/config.rs | `DEFAULT_TIMEOUT_MS` 与文档 | D3 | 1.2 |
| S/tests/unit/codeagent/context_prompt_optimize/tests.rs | optimize 用例 | Test Design T1～T5 | 1.1、1.2 |
| S/tests/support/fake_model.rs | `Reply::Then`（先长后短的回复脚本） | D2 | 1.1 |
| S/src/codeagent/context_prompt_suggestion/filter.rs | 词数、白名单、句末标点 | D4 | 1.3、1.4 |
| S/tests/unit/codeagent/context_prompt_suggestion/tests.rs | suggestion 用例 | Test Design T6～T12 | 1.3、1.4 |
| S/src/codeagent/compact_auto/state.rs | `InFlightCompaction` 守卫 | D5 | 1.5、1.6 |
| S/src/codeagent/compact_auto/compact_auto.rs | 守卫接入 `start_compaction` | D5 | 1.6 |
| S/tests/unit/codeagent/compact_auto/tests.rs | 守卫用例 | Test Design T13、T14 | 1.5、1.6 |
| S/src/codeagent/compact_llm/compact_llm.rs | 摘要模型调用日志 | D6 | 1.6 |
| S/src/codeagent/context_recap/context_recap.rs | 轮次不足的诊断日志 | D7 | 1.7 |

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

### D3. optimize 默认时限

`DEFAULT_TIMEOUT_MS` 由 `30_000` 改为 `120_000`。依据：Small 角色未配置时回落到主模型，输出 800～3000 token 的改写在 30 s 内经常完不成；recap（256 token）与 suggestion（64 token）仍用各自更短的时限，不受影响。配置键 `promptOptimizer.timeoutMs` 语义不变。

### D4. suggestion 的词数与句末标点

词数 `count_words(text)`：按空白分段；每段里中日韩表意文字（平假名、片假名、统一表意文字及扩展、谚文、兼容区）每 2 个计 1 词（向上取整），非中日韩的字母数字连续段每段计 1 词；两者都为 0 的段计 1 词（保持纯标点段的原口径）。英文文本的计数与原来的空白切分完全一致。

`too_few_words` 的白名单补充中文等价词 `ALLOWED_SINGLE_WORDS_CJK`（继续、好的、好、是的、对、可以、行、提交、推送、部署、停止、退出、检查、开始），与英文白名单同一位置判定；斜杠命令豁免不变。

多句判定在原有 `[.!?]\s+[A-Z]` 之外，增加中文句末标点 `。！？`：其后（可跨空白）紧跟任意非标点字符即视为新句。

### D5. 自动压缩在途守卫

现状：`begin_attempt` 置 `compacting = true`，只有 `record_outcome → apply_tracking` 或 compact 服务缺席分支会复位；压缩 future 在登记结果前被丢弃（运行取消使生命周期回调被中断）时标记永久保留，之后同一会话的 `begin_compaction` 一直返回 `false`，自动压缩被静默跳过。

决定：`InFlightCompaction` 守卫在 `start_compaction` 入口创建，持有 `sessions` 与 `session_id`，`Drop` 时若会话状态仍在则调用 `end_compaction()`。`apply_tracking` 的复位保留，`end_compaction` 幂等；会话已被 `session.closed` 清理时不重建状态。

### D6. 摘要模型调用日志

`RuntimeSummaryClient::summarize` 在发出调用前记 info `compact_llm_model_call_started`（`session_id`、`system_chars`、`transcript_chars`）；收到第一个分块时记 debug `compact_llm_model_first_chunk`（`elapsed_ms`）；终态时记 info `compact_llm_model_call_finished`（`elapsed_ms`、`first_chunk_ms`、`text_chars`）或 warn `compact_llm_model_call_failed`（`elapsed_ms`、`first_chunk_ms`、`category`）。

### D7. recap 轮次诊断

`generate` 的快路径在 `count_llm_turns(messages) < MIN_LLM_TURNS_FOR_RECAP` 时，先记 debug `recap_insufficient_llm_turns`（`session_id`、`llm_turns`、`messages`、`required_turns = 5`），再返回 `NoTurn`。

## Test Design

期望值均为字面量，在写测试前锁定。`S` 同文件结构表。

| 编号 | 用例 | 输入 | 期望 |
|---|---|---|---|
| T1 | 配置上限低于分档 | `max_output_chars = 500`，输入 600 个 `a`（分档 900） | 提示词含「长度限制：500 characters。」；`remaining_tokens == 500` |
| T2 | 默认配置不改变分档 | 默认配置，输入「fix the login flow」（19 字符） | 提示词含「长度限制：800 characters。」；`remaining_tokens == 800` |
| T3 | 超限重试成功 | 第一次回复 3001 个 `x`，第二次回复「Fix login.」 | `Ok("Fix login.")`；调用 2 次；第 2 次提示词含「上一次改写」与「3000 characters」，第 1 次不含「上一次改写」 |
| T4 | 重试仍超限 | 两次都回复 3001 个 `x` | `Err(OutputTooLong { original: "fix the login flow" })`；调用 2 次 |
| T5 | 默认时限 | `PromptOptimizerConfig::default()` | `timeout_ms == 120_000` |
| T6 | 中文整句 | `should_filter_suggestion("继续修复登录问题")` | `None`；端到端 `Reply::Text("继续修复登录问题")` 返回建议文本 |
| T7 | 白名单外的中文单词 | `should_filter_suggestion("修复")` | `Some(TooFewWords)` |
| T8 | 白名单内的中文单词 | `should_filter_suggestion("继续")` | `None` |
| T9 | 混排 | `should_filter_suggestion("修复login问题")` | `None` |
| T10 | 词数上限边界 | 24 字「请帮我把这个函数改成异步实现并且补上单元测试用例」、25 字同句加「吧」 | 24 字 `None`；25 字 `Some(TooManyWords)` |
| T11 | 中文句末标点 | 「打开文件。然后保存」 | `Some(MultipleSentences)` |
| T12 | 中文逗号不是句末 | 「打开文件，然后保存」 | `None` |
| T13 | 守卫释放 | `compacting = true` 后创建并丢弃守卫 | `compacting == false`；再次 `begin_compaction()` 返回 `true` |
| T14 | 会话已清理 | 守卫释放前从映射移除会话 | 映射不含该会话 |
