# 续推策略 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 让 Loop 在正常运行即将结束时也询问扩展是否继续，允许扩展附带一段交给下一轮模型请求的追加输入，并把追加输入和中止时的终止说明标记为不推送给客户端。

**Architecture:** 契约仓给 `Continuation` 新增可选字段 `input`。引擎把每轮结算后的判定改成“出错的轮次和模型没有工具调用的轮次都询问扩展”；扩展要求继续时，引擎把追加输入作为一条用户消息写入会话（没有会话服务时留在运行内），并标记 `is_mute`。终止说明改为 `is_mute`。设计文档、hook 兼容说明和端到端用例的通过标准同步更新。

**Tech Stack:** Rust 2024、tokio、Cordis `cordis-plugin-sdk` 的 `Event` 与 waterfall、serde；契约仓 `CodeAgentContracts`。

**Spec:** `docs/superpowers/specs/2026-12-09-continuation-strategy-design.md`。执行每个任务前先读它的第 2、3、4、5 节。

## Global Constraints

- 契约仓只做向后兼容的新增：`Continuation` 新增带 `#[serde(default)]` 的 `input: Option<String>`。不改 `LoopContinuationInput`、事件名和 `ContinuationRecord`。
- 两个仓库的改动都先停在本地分支，不推送。契约仓的分支 `feat/continuation-input` 从契约仓远端最新的 `origin/master` 新建；本仓的分支 `feat/continuation-strategy` 从本仓远端最新的 `origin/master` 新建。新建分支前先在两个仓库里执行 `git fetch origin`。两个仓库里的本地 `master` 都不动。
- 本仓开发期间用 `[patch."https://gitcode.com/rit-cac/CodeAgentContracts.git"]` 把 `Cargo.lock` 里所有来自 `CodeAgentContracts.git` 的包指向本地契约检出。这些包之间用本地路径相互依赖，所以必须全部一起指向，只替换一部分会让同一个包出现两个版本。
- 补丁写在本仓的 `.cargo/config.toml` 里。这个文件受 git 跟踪，加上补丁后会显示为已修改。**绝对不要提交它**：它记着本机的绝对路径，提交后会让别人的构建失败。不要把补丁写进 `Cargo.toml`。
- 每次提交前运行 `git diff --cached --name-only`，确认输出里没有 `.cargo/config.toml`、`Cargo.lock` 和 `examples/plugins/tools/uppercase-wasi/guest/Cargo.lock`。补丁会让后两个锁文件发生变化，这些变化同样不能提交。如果有，用 `git restore --staged <文件>` 逐个取消暂存，再提交。
- 补丁会让 `Cargo.lock` 发生变化。不要提交 `Cargo.lock` 的这部分变化。
- 本仓的提交标题格式是 `[Feature] 一句话描述` 或 `[Doc] 一句话描述`，正文按 `.gitmessage` 模板。提交前用 `python -B scripts/check_commit_message.py <消息文件>` 检查，用 `git commit -F <消息文件>` 提交。消息文件放在被忽略的 `tmp/` 目录下，提交后删除。契约仓的提交标题沿用它现有的 `[Feature] 一句话描述` 格式。
- 本仓每次提交前运行 `python -B scripts/check_test_layout.py` 和 `python -B scripts/check_plugin_boundaries.py`，两者都要通过。
- 所有结构体字段和方法都要有注释。单元测试放在 `tests/unit/<源码相对路径>/`，用 `#[cfg(test)]` 加 `#[path]` 挂载；`src/` 下不放测试。
- 不要 `git add` 属于用户在途工作的文件：`CLAUDE.MD`、`apps/server/logs/`、`nul`、`五子棋.html`、`docs/superpowers/plans/2026-12-08-agent-runtime-events.md`。提交时只按路径添加本任务改动的文件。
- 不要运行 `cargo fmt --all`，这台机器上它会因为路径过长报 `os error 206`。用 `rustfmt --check --edition 2024 <单个文件>` 检查改动过的文件。不带 `--edition 2024` 时 rustfmt 按 Rust 2015 解析，会在 `?` 运算符和 `async` 这类语法上报错，检查结果没有意义。
- 验证时只针对改动的包使用 `-p <包名>`，不使用 `--workspace`。
- 本仓的 cargo 命令前加 `CARGO_TARGET_DIR=D:/Projects/tmp/CodeAgentCore/target-continuation`，使用独立的构建目录，避免与 IDE 或其他构建互相干扰。
- `cargo test` 遇到第一个失败的测试目标就会停下。需要完整结果时加 `--no-fail-fast`。`--lib` 后面不要再加测试名过滤。
- 日志里不写提示词、模型响应、工具入参与输出和文件内容。
- `e2e` 目录是独立的 git 仓库，本仓不跟踪它。对它的修改在它自己的仓库里提交。

## Review Focus

下面是设计稿要求、但实现时容易漏掉的行为。每一条都对应一个测试，放在负责对应代码的任务里。

1. 监听器要求继续，但 `input` 没有设置、是空字符串或全是空白：不写入会话，下一轮的请求里不增加消息（Task 4，Task 5）。
2. 扩展要求继续后，下一轮又正常结束，引擎会再次询问扩展。测试里的监听器只在第一轮要求继续，否则测试不会结束（Task 4）。
3. 没有宿主上下文的运行（`LoopEngine::new()` 之后没有调用 `with_plugin_ctx`）正常结束时：不调用任何监听器，但要写一条不继续的续推记录（Task 3）。
4. 续推次数已用完时监听器要求继续并附带输入：运行以“已停止”结束，追加输入不写入会话（Task 5）。
5. 模型正常结束的轮次被扩展叫停，或者这个轮次上的续推 waterfall 自己出错：前者不询问扩展，后者按不继续处理并以“完成”结束（Task 2，Task 5）。
6. 终止说明静音之后，会话服务不再发布它的消息事件。这一点由会话插件已有的测试 `a_muted_message_does_not_emit_message_created` 保证，本计划不重复验证；Task 6 只检查终止说明带上了静音标记。

---

### Task 0: 准备两个仓库的分支和契约补丁

**Files:**
- Modify（只在本地，不提交）: `.cargo/config.toml`（本仓，受 git 跟踪，见全局约束）
- Modify（只在本地，不提交）: `Cargo.lock`（本仓）

**Interfaces:**
- Consumes: 无。
- Produces: 契约仓的分支 `feat/continuation-input`（基于契约仓远端最新的 `origin/master`）；本仓的分支 `feat/continuation-strategy`（基于 `origin/master`）；本仓的 `[patch]` 配置，后面的任务编译时使用本地契约检出。

- [ ] **Step 1: 在契约仓从远端最新的代码新建分支**

```bash
cd D:/Projects/tmp/CodeAgentContracts
git status --short
git fetch origin
git switch -c feat/continuation-input origin/master
git log --oneline -1
git rev-parse origin/master
```

Expected: `git status --short` 没有输出，说明工作区是干净的；最后两行是同一个提交。如果工作区不干净，停下来，不要改动现有的改动。

- [ ] **Step 2: 在本仓从 `origin/master` 新建分支**

```bash
cd D:/Projects/tmp/CodeAgentCore
git fetch origin
git switch -c feat/continuation-strategy origin/master
git log --oneline -1
git rev-parse origin/master
```

Expected: 最后两行是同一个提交。切换分支后，未跟踪的文件（`CLAUDE.MD`、`nul` 等）仍然留在工作区，不要删除它们。

- [ ] **Step 3: 把设计稿和计划文件提交到新分支**

设计稿和计划文件目前是未跟踪的文件。仓库里以往的做法是把它们随代码一起提交，Task 7 也要修改设计稿，所以先在这里提交它们。提交信息文件 `tmp/commit-msg.txt`（`tmp/` 已被 git 忽略）：

```
[Doc] 续推策略的设计和实现计划

# 自测与验证
- *类型：* [ ] Bug [ ] Feature [x] Doc [ ] Other:
- *验证方式：* [ ] 单元测试  [ ] 集成测试  [ ] 本地联调/手工验证  [x] 无需代码测试
- *覆盖场景：* 无。这份提交只加入设计稿和实现计划。
- *异常/边界检查：* 无。
- *潜在影响与风险：* 只增加文档，不影响代码。
- *验证截图：* 无

# 关联信息
- *Refs / Closes：*
```

```bash
cd D:/Projects/tmp/CodeAgentCore
python -B scripts/check_commit_message.py tmp/commit-msg.txt
git add docs/superpowers/specs/2026-12-09-continuation-strategy-design.md docs/superpowers/plans/2026-12-09-continuation-strategy.md
git commit -F tmp/commit-msg.txt
rm tmp/commit-msg.txt
git log --oneline -1
```

Expected: 提交成功，只包含这两个文件。不要用 `git add -A` 或 `git add .`，工作区里还有属于用户在途工作的未跟踪文件。

- [ ] **Step 4: 在本仓的 `.cargo/config.toml` 末尾追加补丁段**

```toml
[patch."https://gitcode.com/rit-cac/CodeAgentContracts.git"]
core-contracts = { path = "D:/Projects/tmp/CodeAgentContracts/crates/core-contracts" }
core-domain-events = { path = "D:/Projects/tmp/CodeAgentContracts/crates/core-domain-events" }
core-proto = { path = "D:/Projects/tmp/CodeAgentContracts/crates/core-proto" }
core-wire = { path = "D:/Projects/tmp/CodeAgentContracts/crates/core-wire" }
agent-runtime-contracts = { path = "D:/Projects/tmp/CodeAgentContracts/crates/agent-runtime-contracts" }
authorization-and-approval-contracts = { path = "D:/Projects/tmp/CodeAgentContracts/crates/authorization-and-approval-contracts" }
background-jobs-contracts = { path = "D:/Projects/tmp/CodeAgentContracts/crates/background-jobs-contracts" }
configuration-and-feature-flags-contracts = { path = "D:/Projects/tmp/CodeAgentContracts/crates/configuration-and-feature-flags-contracts" }
context-management-contracts = { path = "D:/Projects/tmp/CodeAgentContracts/crates/context-management-contracts" }
fs-contracts = { path = "D:/Projects/tmp/CodeAgentContracts/crates/fs-contracts" }
identity-and-credentials-contracts = { path = "D:/Projects/tmp/CodeAgentContracts/crates/identity-and-credentials-contracts" }
model-access-contracts = { path = "D:/Projects/tmp/CodeAgentContracts/crates/model-access-contracts" }
observability-service-contracts = { path = "D:/Projects/tmp/CodeAgentContracts/crates/observability-service-contracts" }
plugin-framework-contracts = { path = "D:/Projects/tmp/CodeAgentContracts/crates/plugin-framework-contracts" }
sdk-integration-contracts = { path = "D:/Projects/tmp/CodeAgentContracts/crates/sdk-integration-contracts" }
storage-contracts = { path = "D:/Projects/tmp/CodeAgentContracts/crates/storage-contracts" }
task-jobs-contracts = { path = "D:/Projects/tmp/CodeAgentContracts/crates/task-jobs-contracts" }
tool-execution-contracts = { path = "D:/Projects/tmp/CodeAgentContracts/crates/tool-execution-contracts" }
```

- [ ] **Step 5: 确认补丁生效，并且现有代码能编译**

```bash
cd D:/Projects/tmp/CodeAgentCore
CARGO_TARGET_DIR=D:/Projects/tmp/CodeAgentCore/target-continuation cargo check -p codeagent-plugin-agent-runtime --all-targets 2>&1 | tail -20
git status --short
```

Expected: 编译成功。`git status --short` 里出现 ` M Cargo.lock`，这是补丁造成的，后面的任务还要用，不要还原，也不要提交它。如果编译失败并提示找不到某个包，对照 `Cargo.lock` 里 `source = "git+https://gitcode.com/rit-cac/CodeAgentContracts.git#..."` 的包名，在补丁段里补上遗漏的条目。

---

### Task 1: 契约新增 `Continuation.input`

**Files:**
- Modify: `crates/agent-runtime-contracts/src/execution-and-scheduling/loop.rs`（契约仓）
- Modify: `crates/agent-runtime-contracts/tests/execution_and_scheduling.rs`（契约仓）
- Modify: `CHANGELOG.md`（契约仓）

**Interfaces:**
- Consumes: Task 0 建立的契约分支。
- Produces: `Continuation` 多出一个字段 `pub input: Option<String>`，带 `#[serde(default)]`。

- [ ] **Step 1: 写失败的测试**

在 `crates/agent-runtime-contracts/tests/execution_and_scheduling.rs` 末尾追加。文件顶部的 `use` 如果没有引入 `Continuation` 和 `serde_json`，按这个文件已有的写法补上。

```rust
/// `Continuation` 可以附带一段追加输入；旧数据没有这个字段时能正常读取。
#[test]
fn continuation_input_is_optional_for_older_data() {
    let older: Continuation = serde_json::from_str(
        r#"{"is_continue":true,"source":"hook","reason":"incomplete"}"#,
    )
    .expect("没有 input 字段的数据仍然可以读取");
    assert_eq!(older.input, None);

    let current: Continuation = serde_json::from_str(
        r#"{"is_continue":true,"source":"hook","reason":"incomplete","input":"answer part two"}"#,
    )
    .expect("带 input 字段的数据可以读取");
    assert_eq!(current.input.as_deref(), Some("answer part two"));
}
```

- [ ] **Step 2: 运行测试，确认它失败**

```bash
cd D:/Projects/tmp/CodeAgentContracts
cargo test -p agent-runtime-contracts --test execution_and_scheduling continuation_input 2>&1 | tail -15
```

Expected: 编译失败，错误是 `Continuation` 没有名为 `input` 的字段。

- [ ] **Step 3: 给 `Continuation` 加上字段**

在 `crates/agent-runtime-contracts/src/execution-and-scheduling/loop.rs` 的 `pub struct Continuation` 里，`reason` 之后加上：

```rust
    /// 扩展要求继续时，附带交给下一轮模型请求的一段文字；不要求继续时忽略。
    #[serde(default)]
    pub input: Option<String>,
```

- [ ] **Step 4: 运行测试，确认通过**

```bash
cd D:/Projects/tmp/CodeAgentContracts
cargo test -p agent-runtime-contracts 2>&1 | tail -15
```

Expected: 全部通过，包括新加的测试。

- [ ] **Step 5: 在 `CHANGELOG.md` 的「待发布」下追加一条**

```
- `agent-runtime-contracts` 的 `Continuation` 新增可选字段 `input`：扩展要求继续时，可以附带一段交给下一轮模型请求的文字。缺省为空，旧数据不受影响。
```

- [ ] **Step 6: 提交，不推送**

```bash
cd D:/Projects/tmp/CodeAgentContracts
git add crates/agent-runtime-contracts/src/execution-and-scheduling/loop.rs crates/agent-runtime-contracts/tests/execution_and_scheduling.rs CHANGELOG.md
git commit -m "[Feature] 续推结果新增可选的追加输入字段"
git log --oneline -1
```

---

### Task 2: 判定逻辑改为两种轮次都询问扩展

本任务只改判定顺序和续推记录，不处理追加输入。先把现有测试改到与新规则一致，后面的任务在此基础上加功能。

**Files:**
- Modify: `crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/decision.rs`
- Modify: `crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/engine.rs`（`run_turns`、`decide_after_error`、`begin_retry`、`ask_for_retry`）
- Modify: `crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/context.rs`（只改 `check_model_budget` 上方注释里的一个函数名）
- Test: `crates/core/plugins/execution-and-scheduling/agent-runtime/tests/unit/v2/loop_runtime/decision.rs`
- Test: `crates/core/plugins/execution-and-scheduling/agent-runtime/tests/loop.rs`

**Interfaces:**
- Consumes: 无（本任务不读取 `Continuation.input`）。
- Produces:
  - `TurnCheck::Ask { fails: bool }`，取代原来的 `TurnCheck::Retry`。`fails` 为真表示本轮出错，扩展不要求继续时运行以“失败”结束；为假表示模型没有工具调用，扩展不要求继续时以“完成”结束。
  - `LoopEngine::decide_after_ask(&self, ctx: &mut LoopContext, fails: bool) -> TurnDecision`，取代原来的 `decide_after_error`。
  - `LoopEngine::ask_for_continuation(&self, ctx: &mut LoopContext) -> Continuation`，取代原来的 `ask_for_retry`。
  - `LoopEngine::begin_continuation(&self, ctx: &mut LoopContext) -> TurnDecision`，取代原来的 `begin_retry`。Task 4 会把它改成 `async fn begin_continuation(&self, ctx: &mut LoopContext, decision: &Continuation) -> Result<TurnDecision, String>`。

- [ ] **Step 1: 改写单元测试**

修改 `tests/unit/v2/loop_runtime/decision.rs`。`settled_turn`、`transient_error` 和文件顶部的 `use` 不变。

把 `a_final_answer_completes_and_tool_calls_continue` 改名为 `a_final_answer_asks_and_tool_calls_continue`，第一个断言改为：

```rust
    assert_eq!(
        engine.check_turn_end(&settled_turn(Vec::new(), Vec::new())),
        TurnCheck::Ask { fails: false }
    );
```

第二个断言（有工具调用时返回 `TurnCheck::Decided(TurnDecision::NextTurn)`）不变。

把 `an_error_asks_for_a_retry_only_once` 改名为 `an_error_asks_unless_it_is_already_a_retry`，第一个断言改为：

```rust
    assert_eq!(engine.check_turn_end(&ctx), TurnCheck::Ask { fails: true });
```

其余断言不变。`interruption_and_extension_stop_win_over_an_error` 不变。

- [ ] **Step 2: 运行单元测试，确认它失败**

```bash
cd D:/Projects/tmp/CodeAgentCore
CARGO_TARGET_DIR=D:/Projects/tmp/CodeAgentCore/target-continuation cargo test -p codeagent-plugin-agent-runtime --lib decision 2>&1 | tail -20
```

Expected: 编译失败，错误是没有名为 `Ask` 的变体。

- [ ] **Step 3: 修改 `decision.rs`**

把 `TurnCheck` 的 `Retry` 变体换成 `Ask { fails: bool }`，并把 `check_turn_end` 的最后两条分支改为“出错时询问、没有工具调用时询问、有工具调用时进入下一轮”：

```rust
/// 需要询问扩展才能得出结论的检查结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum TurnCheck {
    /// 需要询问扩展是否继续。`fails` 为真表示本轮出错，扩展不要求继续时运行以“失败”结束；
    /// 为假表示模型没有工具调用，扩展不要求继续时以“完成”结束。
    Ask {
        /// 本轮是否出错。
        fails: bool,
    },
    /// 已经得出结论。
    Decided(TurnDecision),
}
```

`check_turn_end` 的函数体从 `if let Some(error) = ctx.turn_error()` 开始改为：

```rust
        if let Some(error) = ctx.turn_error() {
            return if state.already_retried(error.reason) {
                TurnCheck::Decided(TurnDecision::Stop(LoopOutcome::Failed))
            } else {
                TurnCheck::Ask { fails: true }
            };
        }
        if ctx.current_turn.tool_calls.is_empty() {
            TurnCheck::Ask { fails: false }
        } else {
            TurnCheck::Decided(TurnDecision::NextTurn)
        }
```

函数上方注释里的检查顺序改为“中断、扩展叫停、同一个错误的重试、出错、没有工具调用、有工具调用”。枚举上方原来的注释“不需要询问扩展就能得出的检查结果”改为“每轮结算后的检查结果：需要询问扩展，或已经得出结论”。

- [ ] **Step 4: 修改 `engine.rs` 的轮次调度**

`run_turns` 里处理检查结果的 `match` 改为：

```rust
            let decision = match check {
                TurnCheck::Decided(decision) => decision,
                TurnCheck::Ask { fails } => self.decide_after_ask(ctx, fails).await,
            };
```

`run_turns` 上方注释中的“只有出错时才询问扩展是否重试”改为“出错或模型没有工具调用时询问扩展是否继续”。

`decide_after_error` 改名为 `decide_after_ask`，增加参数 `fails: bool`，函数体改为：

```rust
    /// 询问扩展是否继续；扩展要求继续时安排下一轮，否则按本轮是否出错结束运行。
    ///
    /// 本轮出错且用量未知时不询问扩展：用量未知时无法保证继续不超出预算。
    /// 以失败结束的运行由轮次调度统一登记失败。
    pub(super) async fn decide_after_ask(
        &self,
        ctx: &mut LoopContext,
        fails: bool,
    ) -> TurnDecision {
        if fails && ctx.usage_unknown {
            return TurnDecision::Stop(LoopOutcome::Failed);
        }
        if self.ask_for_continuation(ctx).await.is_continue {
            return self.begin_continuation(ctx);
        }
        if fails {
            TurnDecision::Stop(LoopOutcome::Failed)
        } else {
            TurnDecision::Stop(LoopOutcome::Completed)
        }
    }
```

`begin_retry` 改名为 `begin_continuation`，注释改为“安排下一次继续；会超出续推次数上限时改为按预算停止”，函数体不变。

`ask_for_retry` 改名为 `ask_for_continuation`，注释改为“调用续推 waterfall，返回扩展的决定；waterfall 自身出错时按不继续处理”，函数体不变。

`context.rs` 的 `check_model_budget` 上方注释里写着“是否允许重试由 decide_after_error 判断”，把函数名改为 `decide_after_ask`。只改注释里的这个名字，函数本身不变。

有两处注释要先按本任务提交的代码如实描述，Task 4 再随实现更新：

- `begin_continuation` 的注释不写“会超出续推次数上限时改为按预算停止”。本任务之后，它只在出错的轮次上检查续推次数；模型正常结束的轮次上，这个上限在开启下一轮时由 `allow_turn` 检查。注释写为“安排出错的轮次之后的重试；重试会超出续推次数上限时改为按预算停止”。
- `check_turn_end` 上方注释里的检查顺序共有六项，其中没有“出错且用量未知”。这一条在 `decide_after_ask` 里判断，所以出错的轮次并不一定会询问扩展。在注释的检查顺序之后补一句：“出错且用量未知时不询问扩展，直接以失败结束，见 `decide_after_ask`。”

- [ ] **Step 5: 运行单元测试，确认通过**

```bash
cd D:/Projects/tmp/CodeAgentCore
CARGO_TARGET_DIR=D:/Projects/tmp/CodeAgentCore/target-continuation cargo test -p codeagent-plugin-agent-runtime --lib decision 2>&1 | tail -20
```

Expected: `decision` 模块的 3 个单元测试全部通过。

- [ ] **Step 6: 运行 `tests/loop.rs`，找出受新规则影响的集成测试**

```bash
cd D:/Projects/tmp/CodeAgentCore
CARGO_TARGET_DIR=D:/Projects/tmp/CodeAgentCore/target-continuation cargo test -p codeagent-plugin-agent-runtime --test loop 2>&1 | tail -40
```

Expected: `tests/loop.rs` 先因为两处结构体字面量缺少字段 `input` 而编译失败，补上这个字段（见 Step 7）之后重新运行，有 3 个测试失败：`turns_finalize_once_and_continue_after_turn_end`、`context_limit_can_recover_with_known_usage`、`finalize_error_can_be_retried`。第一个和第二个失败的原因是续推记录的数量比原来多；其中 `finalize_error_can_be_retried` 使用的监听器对每次询问都要求继续，新规则下运行会一直继续，这个测试会卡住不结束，超过cargo 默认的超时后才报告失败。这 3 个测试在下一步修改。如果失败的测试不在这 3 个之内，停下来，先弄清原因。

`same_error_is_not_retried_twice`、`different_error_gets_a_new_retry`、`continuation_limit_blocks_a_requested_retry`、`handler_after_and_finalize_errors_are_retained_in_order` 的断言在新规则下不变：前三个的运行都在出错的轮次上结束，正常结束的轮次不出现。最后一个测试的模型请求失败且没有报告用量，按设计稿 2.1 第 4 条，出错且用量未知时直接失败，不询问扩展，所以没有续推记录。

- [ ] **Step 7: 修改受影响的集成测试**

修改 `tests/loop.rs`。新规则下，模型正常结束的每一轮都会询问扩展，所以重试成功的那一轮之后也会多一次询问、多一条续推记录。

先补上 Task 1 新增的字段：`retry_every_error` 和 `retry_first_error` 里构造 `Continuation` 的地方，在 `reason: "retry".into(),` 之后各加一行 `input: None,`。不加这两行，这个测试文件无法编译。

`retry_every_error` 的注释写的是“只要出错就要求重试”，但它原来的实现不看入参，对每次询问都要求继续。新规则下模型正常结束的轮次也会询问，用它并且模型会给出最终答复的测试永远不会结束。把它的闭包改成只在出错时要求继续：

```rust
/// 登记一个监听器：只要本轮出错就要求重试；模型正常结束的轮次不要求继续。
fn retry_every_error(plugin_ctx: &PluginRunContext) {
    plugin_ctx
        .on::<LoopContinuationWaterfall>(Listener::around(
            |_, input: LoopContinuationInput, next| {
                Box::pin(async move {
                    if input.error.is_some() {
                        Ok(Continuation {
                            is_continue: true,
                            source: "test".into(),
                            reason: "retry".into(),
                            input: None,
                        })
                    } else {
                        next.run(input).await
                    }
                })
            },
        ))
        .unwrap();
}
```

`turns_finalize_once_and_continue_after_turn_end`：第 1 轮有工具调用，不询问扩展；第 2 轮模型给出最终答复，询问一次，没有监听器要求继续。把 `assert!(report.continuation_history.is_empty())` 和它上方的注释改为：

```rust
    // 有工具调用的第 1 轮不询问扩展；模型给出最终答复的第 2 轮询问一次，没有监听器要求继续。
    assert_eq!(report.continuation_history.len(), 1);
    assert!(!report.continuation_history[0].is_continue);
    assert!(!report.continuation_history[0].started_next_turn);
```

`finalize_error_can_be_retried`：第 1 轮的结算钩子出错，第 2 轮正常结束。它现在使用的 `retry_every_error` 只在出错时要求继续（见下文对这个辅助函数的修改），而第 1 轮的结算钩子错误让这一轮成为出错的轮次，所以它会要求继续；第 2 轮正常结束，没有错误，它不再要求继续。不过这个测试仍然不能使用 `retry_first_error`：那个监听器断言 `input.turn.finalize_complete`，而这里第 1 轮的结算钩子故意失败，`finalize_complete` 为假。

把 `retry_first_error` 拆成两层，让两个测试共用“只在第 1 次询问时要求继续”这一段逻辑。新增辅助函数 `continue_on_first_ask`，`retry_first_error` 改为只做它自己的检查，然后登记共用的那段逻辑：

```rust
/// 登记一个监听器：只在第 1 次询问时要求继续，之后的询问交给后续监听器。
fn continue_on_first_ask(plugin_ctx: &PluginRunContext) {
    plugin_ctx
        .on::<LoopContinuationWaterfall>(Listener::around(
            |_, input: LoopContinuationInput, next| {
                Box::pin(async move {
                    if input.turn_count == 1 {
                        Ok(Continuation {
                            is_continue: true,
                            source: "test".into(),
                            reason: "retry".into(),
                            input: None,
                        })
                    } else {
                        next.run(input).await
                    }
                })
            },
        ))
        .unwrap();
}

/// 登记一个监听器：核对每次询问都发生在结算之后；之后的决定由后续监听器给出。
fn retry_first_error(plugin_ctx: &PluginRunContext) {
    plugin_ctx
        .on::<LoopContinuationWaterfall>(Listener::around(
            |_, input: LoopContinuationInput, next| {
                Box::pin(async move {
                    assert!(input.turn.finalize_complete);
                    next.run(input).await
                })
            },
        ))
        .unwrap();
    continue_on_first_ask(plugin_ctx);
}
```

`retry_first_error` 的注释不再写“第 1 轮出错后要求重试一次”，因为要求继续的条件是“第 1 次询问”，与是否出错无关；是否出错由使用它的测试决定。

`finalize_error_can_be_retried` 里把 `retry_every_error(&plugin_ctx)` 换成 `continue_on_first_ask(&plugin_ctx)`，并把下面这条断言：

```rust
    assert_eq!(calls.load(Ordering::SeqCst), 1);
```

改为：

```rust
    // 出错的那一轮询问一次；重试的那一轮正常结束，又询问一次。
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(r.continuation_history.len(), 2);
    assert!(r.continuation_history[0].is_continue && r.continuation_history[0].started_next_turn);
    assert!(!r.continuation_history[1].is_continue);
```

两次询问的 `turn_count` 分别是 1 和 2，所以这个监听器只在第 1 次要求继续。

`context_limit_can_recover_with_known_usage`：它已经使用 `retry_first_error`。把 `assert_eq!(calls.load(Ordering::SeqCst), 1)` 改为：

```rust
    // 出错的那一轮询问一次；重试的那一轮正常结束，又询问一次。
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    // 每次询问都写一条续推记录。
    assert_eq!(r.continuation_history.len(), 2);
    assert!(r.continuation_history[0].is_continue && r.continuation_history[0].started_next_turn);
    assert!(!r.continuation_history[1].is_continue);
```

`handler_after_and_finalize_errors_are_retained_in_order`：这个运行里模型请求失败且没有报告用量，出错且用量未知时直接失败，不询问扩展。`assert!(r.continuation_history.is_empty())` 在新规则下仍然成立，这个测试不修改。

`continuation_waterfall_error_fails_the_run_after_finalize`：续推 waterfall 自己出错时不写续推记录，这个断言不变，不需要修改。


在 `tests/loop.rs` 末尾追加一个测试，验证有宿主上下文、但正常运行结束时也会询问：

```rust
/// 模型正常结束时也询问扩展；没有监听器要求继续时运行完成，并留下一条不继续的续推记录。
#[tokio::test]
async fn a_final_answer_asks_the_listeners_before_completing() {
    let (_runtime, plugin_ctx) = model_context(loop_services::final_answer_model()).await;
    let calls = count_continuations(&plugin_ctx);
    let handle = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap();
    let r = handle.run().await;
    assert_eq!(r.outcome, LoopOutcome::Completed);
    assert_eq!(r.turns.len(), 1);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(r.continuation_history.len(), 1);
    assert!(!r.continuation_history[0].is_continue);
    assert!(!r.continuation_history[0].started_next_turn);
}
```

再追加一个测试，验证模型正常结束的轮次被扩展叫停时不询问扩展。它使用这个文件里已有的 `stop_after_model_request` 和 `count_continuations`。

```rust
/// 模型正常结束的轮次被监听器叫停：结果为已停止，不询问扩展是否继续。
#[tokio::test]
async fn an_extension_stop_skips_the_continuation_ask() {
    let (_runtime, plugin_ctx) = model_context(loop_services::final_answer_model()).await;
    let calls = count_continuations(&plugin_ctx);
    stop_after_model_request(&plugin_ctx, "budget-guard");
    let handle = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap();
    let r = handle.run().await;
    assert_eq!(r.outcome, LoopOutcome::Stopped);
    assert_eq!(
        r.stop_reason,
        Some(StopReason::Requested("budget-guard".into()))
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(r.continuation_history.is_empty());
}
```
再追加两个测试。

第一个：模型正常结束的轮次上，监听器要求继续，引擎开启下一轮。第 2 轮模型仍然给出最终答复，这次询问没有监听器要求继续，运行以“完成”结束。它使用上面新增的 `continue_on_first_ask`。

```rust
/// 模型正常结束的轮次上监听器要求继续：开启下一轮；下一轮正常结束且不再被要求继续，运行完成。
#[tokio::test]
async fn a_requested_continuation_after_a_final_answer_opens_the_next_turn() {
    let (_runtime, plugin_ctx) = model_context(loop_services::final_answer_model()).await;
    continue_on_first_ask(&plugin_ctx);
    let r = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap()
        .run()
        .await;
    assert_eq!(r.outcome, LoopOutcome::Completed);
    assert_eq!(r.turns.len(), 2);
    assert_eq!(r.continuation_history.len(), 2);
    assert!(r.continuation_history[0].is_continue && r.continuation_history[0].started_next_turn);
    assert!(!r.continuation_history[1].is_continue);
}
```

第二个：模型正常结束的轮次上，续推 waterfall 还在执行时受理了中止。中止之后不开启下一轮，结果为“被中断”。写法参照 `accepted_abort_blocks_continuation_that_is_already_pending`，把挂起点换成续推 waterfall。

```rust
/// 模型正常结束的轮次上，续推 waterfall 执行期间受理中止：不开启下一轮，结果为被中断。
#[tokio::test]
async fn an_abort_during_the_continuation_ask_interrupts_the_run() {
    let (_runtime, plugin_ctx) = model_context(loop_services::final_answer_model()).await;
    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let (listener_started, listener_release) = (started.clone(), release.clone());
    // 续推 waterfall 先挂起，等中止被受理后再放行。
    plugin_ctx
        .on::<LoopContinuationWaterfall>(Listener::around(
            move |_, input: LoopContinuationInput, next| {
                let (started, release) = (listener_started.clone(), listener_release.clone());
                Box::pin(async move {
                    started.notify_one();
                    release.notified().await;
                    next.run(input).await
                })
            },
        ))
        .unwrap();
    let handle = Arc::new(
        LoopEngine::new()
            .with_plugin_ctx(plugin_ctx)
            .create(input())
            .unwrap(),
    );
    let run = handle.clone();
    let task = tokio::spawn(async move { run.run().await });
    tokio::time::timeout(std::time::Duration::from_secs(2), started.notified())
        .await
        .unwrap();
    assert_eq!(handle.abort(), AbortResult::Accepted);
    release.notify_one();
    let r = task.await.unwrap();
    assert_eq!(r.outcome, LoopOutcome::Interrupted);
    assert_eq!(r.turns.len(), 1);
}
```

这个测试里的监听器放行后调用 `next.run(input)`，后面没有别的监听器，所以这次询问的结果是不继续。如果中止之后引擎没有登记中断，而是按“不继续”正常收尾，结果会是“完成”，测试因此失败。

- [ ] **Step 8: 运行 `tests/loop.rs`，确认通过**

```bash
cd D:/Projects/tmp/CodeAgentCore
CARGO_TARGET_DIR=D:/Projects/tmp/CodeAgentCore/target-continuation cargo test -p codeagent-plugin-agent-runtime --test loop 2>&1 | tail -20
```

Expected: 全部通过。

- [ ] **Step 9: 提交**

提交信息文件 `tmp/commit-msg.txt`（`tmp/` 已被 git 忽略）：

```
[Feature] Loop 正常结束前也询问扩展是否继续

# 自测与验证
- *类型：* [ ] Bug [x] Feature [ ] Doc [ ] Other:
- *验证方式：* [x] 单元测试  [x] 集成测试  [ ] 本地联调/手工验证  [ ] 无需代码测试
- *覆盖场景：* 模型正常结束时询问扩展，没有监听器要求继续则运行完成并写一条续推记录，监听器要求继续则开启下一轮；出错的轮次仍然询问；同一个错误重试过一次后直接失败；有工具调用的轮次不询问；续推 waterfall 执行期间受理中止后不开启下一轮。
- *异常/边界检查：* 出错且用量未知时不询问；模型流没有结果时按失败结束。
- *潜在影响与风险：* 正常结束的运行多一条续推记录；监听续推 waterfall 的插件会多收到正常结束轮次的询问。
- *验证截图：* 无

# 关联信息
- *Refs / Closes：*
```

```bash
cd D:/Projects/tmp/CodeAgentCore
python -B scripts/check_test_layout.py
python -B scripts/check_plugin_boundaries.py
rustfmt --check --edition 2024 crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/decision.rs
rustfmt --check --edition 2024 crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/engine.rs
python -B scripts/check_commit_message.py tmp/commit-msg.txt
git add crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/decision.rs crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/engine.rs crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/context.rs crates/core/plugins/execution-and-scheduling/agent-runtime/tests/unit/v2/loop_runtime/decision.rs crates/core/plugins/execution-and-scheduling/agent-runtime/tests/loop.rs
git commit -F tmp/commit-msg.txt
rm tmp/commit-msg.txt
```

Expected: 各项检查通过，提交成功。`git status --short` 里仍然有 ` M Cargo.lock`，这是正常的。

---

### Task 3: 没有宿主上下文时也写续推记录

设计稿 2.5 要求每次询问扩展都写一条续推记录，包括没有宿主上下文的运行。现在 `ask_for_continuation` 在没有宿主上下文时直接返回默认值，不写记录。

没有宿主上下文时，模型请求阶段不执行任何操作并返回成功，这一轮没有工具调用也没有出错，运行正常完成，结果为“完成”。

**Files:**
- Modify: `crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/engine.rs`（`ask_for_continuation`）
- Test: `crates/core/plugins/execution-and-scheduling/agent-runtime/tests/loop.rs`

**Interfaces:**
- Consumes: Task 2 的 `ask_for_continuation`。
- Produces: 不论有没有宿主上下文，每次调用 `ask_for_continuation` 都写一条续推记录。签名不变。

- [ ] **Step 1: 写失败的测试**

在 `tests/loop.rs` 末尾追加：

```rust
/// 没有宿主上下文时无法询问任何监听器，运行照常完成，并留下一条不继续的续推记录。
#[tokio::test]
async fn a_run_without_a_host_context_still_records_the_continuation() {
    let handle = LoopEngine::new().create(input()).unwrap();
    let r = handle.run().await;
    assert_eq!(r.outcome, LoopOutcome::Completed);
    assert_eq!(r.turns.len(), 1);
    assert_eq!(r.continuation_history.len(), 1);
    assert!(!r.continuation_history[0].is_continue);
    assert_eq!(r.continuation_history[0].source, "");
    assert_eq!(r.continuation_history[0].reason, "");
}
```

- [ ] **Step 2: 运行测试，确认它失败**

```bash
cd D:/Projects/tmp/CodeAgentCore
CARGO_TARGET_DIR=D:/Projects/tmp/CodeAgentCore/target-continuation cargo test -p codeagent-plugin-agent-runtime --test loop a_run_without_a_host_context 2>&1 | tail -20
```

Expected: 失败，原因是 `continuation_history` 的长度是 0，而测试期望 1。

- [ ] **Step 3: 修改 `ask_for_continuation`**

把函数开头的提前返回：

```rust
        let Some(plugin_ctx) = self.plugin_ctx.as_ref() else {
            return Continuation::default();
        };
```

改为先写记录再返回：

```rust
        let Some(plugin_ctx) = self.plugin_ctx.as_ref() else {
            let decision = Continuation::default();
            ctx.record_continuation(decision.clone());
            return decision;
        };
```

在函数注释的末尾补一句“没有宿主上下文时不调用任何监听器，按不继续记录”。

- [ ] **Step 4: 运行 `tests/loop.rs`，确认通过**

```bash
cd D:/Projects/tmp/CodeAgentCore
CARGO_TARGET_DIR=D:/Projects/tmp/CodeAgentCore/target-continuation cargo test -p codeagent-plugin-agent-runtime --test loop 2>&1 | tail -20
```

Expected: 全部通过。

- [ ] **Step 5: 提交**

提交信息文件 `tmp/commit-msg.txt`（`tmp/` 已被 git 忽略）：

```
[Feature] 没有宿主上下文的运行也记录续推决定

# 自测与验证
- *类型：* [ ] Bug [x] Feature [ ] Doc [ ] Other:
- *验证方式：* [ ] 单元测试  [x] 集成测试  [ ] 本地联调/手工验证  [ ] 无需代码测试
- *覆盖场景：* 不带宿主上下文的运行在轮次结算后写一条不继续的续推记录，来源和原因为空。
- *异常/边界检查：* 无宿主上下文时不调用任何监听器。
- *潜在影响与风险：* 不带宿主上下文的运行报告里多一条续推记录。
- *验证截图：* 无

# 关联信息
- *Refs / Closes：*
```

```bash
cd D:/Projects/tmp/CodeAgentCore
rustfmt --check --edition 2024 crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/engine.rs
python -B scripts/check_commit_message.py tmp/commit-msg.txt
git add crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/engine.rs crates/core/plugins/execution-and-scheduling/agent-runtime/tests/loop.rs
git commit -F tmp/commit-msg.txt
rm tmp/commit-msg.txt
```

---

### Task 4: 追加输入写入会话并进入下一轮请求

**Files:**
- Create: `crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/continuation_input.rs`（追加输入的消息构造和写入）
- Modify: `crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/mod.rs`（挂载新模块）
- Modify: `crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/engine.rs`（`decide_after_ask`、`begin_continuation`）
- Modify: `crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/session_append_invoke.rs`（`conversation_message` 改为 `pub(super)`）
- Test: `crates/core/plugins/execution-and-scheduling/agent-runtime/tests/unit/v2/loop_runtime/continuation_input.rs`（新建）
- Test: `crates/core/plugins/execution-and-scheduling/agent-runtime/tests/loop_session_append.rs`

**Interfaces:**
- Consumes: Task 1 的 `Continuation.input`；Task 2 的 `begin_continuation`；`session_append_invoke.rs` 里的 `conversation_message`、`append_message`、`session_service`。
- Produces:
  - `pub(super) fn has_continuation_input(input: Option<&str>) -> bool`：`input` 有值且去掉首尾空白后不为空时为真。
  - `pub(super) fn continuation_message(text: &str, source: &str) -> Message`：构造追加输入的消息。
  - `pub(super) async fn LoopEngine::append_continuation_input(&self, ctx: &mut LoopContext, decision: &Continuation) -> Result<(), String>`：把追加输入写入会话，没有会话服务时留在运行内；写入失败时返回错误说明。
  - `LoopEngine::begin_continuation` 改为 `async fn begin_continuation(&self, ctx: &mut LoopContext, decision: &Continuation) -> Result<TurnDecision, String>`。`Ok` 是轮次决定，`Err` 是追加输入写入失败时的错误说明。

- [ ] **Step 1: 写失败的单元测试**

新建 `tests/unit/v2/loop_runtime/continuation_input.rs`。文件顶部的 `use` 写成：

```rust
use super::*;
use context_management_contracts::session::{MessageKind, MessageRole};
```

`continuation_message`、`has_continuation_input` 和 `serde_json` 通过 `super::*` 从被测模块取得。`Value` 的引入方式以 `session_append_invoke.rs` 顶部为准；如果 `super::*` 带不进 `serde_json`，就在这个测试文件里加上 `use serde_json::json;`，并把下面断言里的 `serde_json::json!` 换成 `json!`。

```rust
/// 追加输入是一条合成的用户消息：落盘、静音，并带有提出续推的来源。
#[test]
fn continuation_input_is_a_muted_synthetic_user_message() {
    let message = continuation_message("answer part two", "hook");

    assert!(matches!(message.role, MessageRole::User));
    assert!(matches!(message.kind, MessageKind::Conversation));
    assert!(matches!(
        message.content.as_slice(),
        [context_management_contracts::session::MessageBlock::Text(text)] if text == "answer part two"
    ));
    assert!(
        message.synthesized,
        "it is written by the loop, not typed by the user"
    );
    assert!(
        message.is_persist,
        "the next request after a restart still sees it"
    );
    assert!(
        message.is_mute,
        "the session service does not announce it to clients"
    );
    assert_eq!(
        message.meta.get("agentContinuation"),
        Some(&serde_json::json!("hook"))
    );
}

/// 来源为空时不写 `agentContinuation` 这个键。
#[test]
fn continuation_input_without_a_source_has_no_marker() {
    let message = continuation_message("go on", "");
    assert!(!message.meta.contains_key("agentContinuation"));
}

/// 没有设置或只包含空白的追加输入视为没有附带输入。
#[test]
fn blank_continuation_input_is_ignored() {
    assert!(!has_continuation_input(None));
    assert!(!has_continuation_input(Some("")));
    assert!(!has_continuation_input(Some("   \n\t")));
    assert!(has_continuation_input(Some("answer part two")));
}
```

- [ ] **Step 2: 写失败的集成测试**

在 `tests/loop_session_append.rs` 末尾追加三个辅助函数和两个测试。

第一个辅助函数装配宿主：发布上下文、模型和会话服务的替身，并调用 `attach_sessions`，让模型请求从会话已写入的消息装配，与生产的上下文插件一致。

```rust
/// 装配宿主：上下文、模型和会话服务的替身；请求从会话已写入的消息装配。
async fn loop_with_session_backed_context(
    model: impl LlmRuntimeApi + 'static,
) -> (PluginRunContext, RecordingSessions) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = TestContext::default();
    publish_context(&runtime, context.clone()).await;
    publish_model(&runtime, model).await;
    let sessions = publish_sessions(&runtime).await;
    context.attach_sessions(&sessions);
    let (plugin_ctx, _fiber) = loop_context(
        &runtime,
        InjectSpec::none()
            .require::<ContextService>()
            .require::<LlmRuntimeService>()
            .optional::<SessionService>(),
    )
    .await;
    (plugin_ctx, sessions)
}
```

第二个辅助函数登记一个监听器：第 1 轮要求继续并附带给定的输入，之后的询问交给后续监听器。

```rust
/// 登记一个监听器：第 1 轮要求继续并附带 `input`，之后的询问交给后续监听器。
fn continue_once_with(plugin_ctx: &PluginRunContext, input: Option<&str>) {
    let text = input.map(str::to_owned);
    plugin_ctx
        .on::<LoopContinuationWaterfall>(Listener::around(move |_, ask: LoopContinuationInput, next| {
            let text = text.clone();
            Box::pin(async move {
                if ask.turn_count == 1 {
                    Ok(Continuation {
                        is_continue: true,
                        source: "reviewer".into(),
                        reason: "go on".into(),
                        input: text,
                    })
                } else {
                    next.run(ask).await
                }
            })
        }))
        .unwrap();
}
```

第三个辅助函数把一次模型请求里各条消息的正文收集起来。`TestModel` 的闭包收到的是 `Option<PrepareCallOptions>`，不是模型请求；模型请求（`AdapterCall`）要到 `prepared` 的闭包里才拿得到。

```rust
/// 一次模型请求里各条消息的正文；没有正文的消息不产生条目。
fn request_texts(call: &AdapterCall) -> Vec<String> {
    call.messages
        .iter()
        .filter_map(|message| match &message.content {
            MessageContent::Text(text) => Some(text.clone()),
            MessageContent::Blocks(blocks) => Some(
                blocks
                    .iter()
                    .filter_map(|block| match block {
                        ContentBlock::Text { text, .. } => Some(text.clone()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
        })
        .collect()
}
```

这个文件顶部需要引入四样东西：`LoopContinuationWaterfall` 加到 `use agent_runtime_contracts::services::execution_and_scheduling::events::{...}` 里；`LoopContinuationInput` 加到 `use agent_runtime_contracts::services::execution_and_scheduling::{LoopFactory, LoopHandle}` 里；`TestContext`、`publish_context`、`publish_sessions` 加到 `use loop_services::{...}` 里；`AdapterCall` 加到 `use model_access_contracts::inference::{...}` 里。`InjectSpec`、`Runtime`、`Listener`、`PluginRunContext` 和 `ContextService` 这个文件已经引入。

第一个测试验证追加输入写入了会话，并且第 2 轮的模型请求带着它。模型每次都给出最终答复，所以监听器只在第 1 轮要求继续，否则运行不会结束。

```rust
/// 监听器要求继续并附带输入：追加输入作为一条静音的用户消息写入会话，第 2 轮的请求带着它。
#[tokio::test]
async fn a_continuation_input_is_written_as_a_muted_user_message_and_reaches_the_next_request() {
    let requests = Arc::new(Mutex::new(Vec::<Vec<String>>::new()));
    let seen = requests.clone();
    let model = TestModel(move |_| {
        let seen = seen.clone();
        Ok(prepared(move |call| {
            seen.lock().unwrap().push(request_texts(&call));
            futures_util::stream::iter(text_chunks()).boxed()
        }))
    });
    let (plugin_ctx, sessions) = loop_with_session_backed_context(model).await;
    continue_once_with(&plugin_ctx, Some("answer part two"));
    let handle = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap();

    let report = handle.run().await;

    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert_eq!(report.turns.len(), 2);
    let appended = sessions.appended();
    let written = appended
        .iter()
        .find(|message| {
            message.meta.get("agentContinuation") == Some(&serde_json::json!("reviewer"))
        })
        .expect("the continuation input is written to the session");
    assert!(written.is_mute && written.synthesized);
    assert!(matches!(written.role, MessageRole::User));
    let requests = requests.lock().unwrap();
    let second = requests.last().expect("the second request was made");
    assert!(
        second.iter().any(|text| text == "answer part two"),
        "the second request carries the continuation input: {second:?}"
    );
}
```

第二个测试验证只有空白的追加输入不写入会话：

```rust
/// 追加输入只有空白时视为没有附带输入：不写入会话，但仍然进入下一轮。
#[tokio::test]
async fn a_blank_continuation_input_is_not_written() {
    let requests = Arc::new(Mutex::new(Vec::<Vec<String>>::new()));
    let seen = requests.clone();
    let model = TestModel(move |_| {
        let seen = seen.clone();
        Ok(prepared(move |call| {
            seen.lock().unwrap().push(request_texts(&call));
            futures_util::stream::iter(text_chunks()).boxed()
        }))
    });
    let (plugin_ctx, sessions) = loop_with_session_backed_context(model).await;
    continue_once_with(&plugin_ctx, Some("  \n "));
    let handle = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap();

    let report = handle.run().await;

    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert_eq!(report.turns.len(), 2);
    assert!(
        sessions
            .appended()
            .iter()
            .all(|message| !message.meta.contains_key("agentContinuation")),
        "a blank continuation input is not written"
    );
    // 只检查会话里没有带标记的消息还不够：实现如果写入了空白文字但没有加标记，上面的断言仍然成立。
    // 所以再核对第 2 轮的请求里没有这段空白文字。
    let requests = requests.lock().unwrap();
    let second = requests.last().expect("the second request was made");
    assert!(
        second.iter().all(|text| text != "  \n "),
        "the second request does not carry a blank continuation input: {second:?}"
    );
}
```

这个测试在实现之前不能通过：一个把空白输入也写进请求的实现会让这段空白出现在第 2 轮的请求里。只断言“会话里没有带 `agentContinuation` 标记的消息”不够，因为完全不处理追加输入的代码也能让那个断言成立。

`reasoning_and_text_model()` 是这个文件里已有的辅助函数，它每次都给出带最终答复的模型回复。

- [ ] **Step 3: 运行测试，确认它们失败**

```bash
cd D:/Projects/tmp/CodeAgentCore
CARGO_TARGET_DIR=D:/Projects/tmp/CodeAgentCore/target-continuation cargo test -p codeagent-plugin-agent-runtime --test loop_session_append continuation_input 2>&1 | tail -20
```

Expected: 编译失败或测试失败。原因是引擎还没有处理追加输入，会话里找不到带 `agentContinuation` 标记的消息。

- [ ] **Step 4: 新建 `continuation_input.rs`**

模块文档写明它负责续推的追加输入。需要引入 `LoopContext`、`LoopEngine`、`Continuation`，以及 `session_append_invoke` 里的 `append_message`、`conversation_message`、`session_service`。消息类型的引入方式照 `session_append_invoke.rs` 顶部。

三个函数的职责：

- `has_continuation_input` 按上面接口部分的描述实现。
- `continuation_message` 以 `conversation_message(MessageRole::User, vec![MessageBlock::Text(text.to_owned())])` 构造消息，然后把 `synthesized` 和 `is_mute` 设为真；`source` 不为空时在 `meta` 里写入键 `agentContinuation`，值为 `source`。每个字段的处理方式见设计稿 3.3 的表格。
- `append_continuation_input` 是 `impl LoopEngine` 里的方法，每个字段和方法都写注释：
  - 有会话服务时，用 `append_message(sessions.as_ref(), &ctx.input.session_id, continuation_message(input, &decision.source))` 写入，把它的错误原样返回。
  - 没有会话服务时（`self.plugin_ctx` 为空，或者 `session_service` 返回 `Ok(None)`），把一段文本作为一条用户消息追加到 `ctx.model_history`：`AdapterMessage { role: Role::User, content: MessageContent::Text(input.to_owned()) }`，返回 `Ok(())`。
  - `session_service` 返回错误时，把错误说明作为 `Err` 返回。
  - 追加输入的文字取自 `decision.input`；它是空白时直接返回 `Ok(())`。

- [ ] **Step 5: 挂载模块并开放 `conversation_message`**

在 `loop_runtime/mod.rs` 的 `mod` 声明里加上 `mod continuation_input;`。

在 `session_append_invoke.rs` 里把 `fn conversation_message` 改为 `pub(super) fn conversation_message`，并在它的注释里补一句“追加输入也使用这个构造函数”。

- [ ] **Step 6: 修改 `engine.rs`**

`begin_continuation` 改为异步并返回 `Result`。它不再依赖本轮的错误：正常结束的轮次没有错误，不登记重试。

```rust
    /// 安排下一次继续；会超出续推次数上限时改为按预算停止。
    ///
    /// 扩展附带了追加输入时，先把它写入会话；写入失败时返回错误，运行以失败结束。
    async fn begin_continuation(
        &self,
        ctx: &mut LoopContext,
        decision: &Continuation,
    ) -> Result<TurnDecision, String> {
        if continuation_budget_exhausted(ctx) {
            ctx.stop(StopReason::MaxContinuations);
            return Ok(TurnDecision::Stop(LoopOutcome::Stopped));
        }
        self.append_continuation_input(ctx, decision).await?;
        if let Some(reason) = ctx.turn_error().map(|error| error.reason) {
            ctx.stop.lock().unwrap().retrying(reason);
        }
        Ok(TurnDecision::NextTurn)
    }
```

`decide_after_ask` 里从 `if self.ask_for_continuation(ctx).await.is_continue` 开始的部分改为：

```rust
        let decision = self.ask_for_continuation(ctx).await;
        if !decision.is_continue {
            return if fails {
                TurnDecision::Stop(LoopOutcome::Failed)
            } else {
                TurnDecision::Stop(LoopOutcome::Completed)
            };
        }
        match self.begin_continuation(ctx, &decision).await {
            Ok(next) => next,
            Err(error) => {
                ctx.record_error(
                    ErrorPhase::Continuation,
                    LoopErrorReason::ContinuationFailed,
                    error,
                );
                TurnDecision::Stop(LoopOutcome::Failed)
            }
        }
```

- [ ] **Step 7: 运行测试，确认通过**

```bash
cd D:/Projects/tmp/CodeAgentCore
CARGO_TARGET_DIR=D:/Projects/tmp/CodeAgentCore/target-continuation cargo test -p codeagent-plugin-agent-runtime --lib continuation_input 2>&1 | tail -20
CARGO_TARGET_DIR=D:/Projects/tmp/CodeAgentCore/target-continuation cargo test -p codeagent-plugin-agent-runtime --test loop_session_append 2>&1 | tail -20
CARGO_TARGET_DIR=D:/Projects/tmp/CodeAgentCore/target-continuation cargo test -p codeagent-plugin-agent-runtime --test loop 2>&1 | tail -20
```

Expected: 单元测试 3 个全部通过；两个集成测试文件里的测试全部通过。

- [ ] **Step 8: 提交**

提交信息文件 `tmp/commit-msg.txt`：

```
[Feature] 扩展要求继续时可以附带追加输入

# 自测与验证
- *类型：* [ ] Bug [x] Feature [ ] Doc [ ] Other:
- *验证方式：* [x] 单元测试  [x] 集成测试  [ ] 本地联调/手工验证  [ ] 无需代码测试
- *覆盖场景：* 追加输入作为一条合成的、静音的用户消息写入会话，带提出续推的来源，并出现在下一轮的模型请求里；没有设置或只有空白时不写入。
- *异常/边界检查：* 写入失败时记一条续推阶段的错误，运行以失败结束。
- *潜在影响与风险：* 没有监听器附带输入时行为不变。静音的消息不推送给客户端，但仍会出现在历史消息接口里。
- *验证截图：* 无

# 关联信息
- *Refs / Closes：*
```

```bash
cd D:/Projects/tmp/CodeAgentCore
python -B scripts/check_test_layout.py
python -B scripts/check_plugin_boundaries.py
rustfmt --check --edition 2024 crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/continuation_input.rs
rustfmt --check --edition 2024 crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/engine.rs
rustfmt --check --edition 2024 crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/session_append_invoke.rs
python -B scripts/check_commit_message.py tmp/commit-msg.txt
git add crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/continuation_input.rs crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/mod.rs crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/engine.rs crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/session_append_invoke.rs crates/core/plugins/execution-and-scheduling/agent-runtime/tests/unit/v2/loop_runtime/continuation_input.rs crates/core/plugins/execution-and-scheduling/agent-runtime/tests/loop_session_append.rs
git commit -F tmp/commit-msg.txt
rm tmp/commit-msg.txt
```

---

### Task 5: 追加输入在出错后的继续、写入失败和续推次数用完时的行为

这三条路径的代码已经由 Task 4 写好，本任务用测试把设计稿 3.2、3.4 和 2.4 的规则固定下来。测试全部放在 `tests/loop_session_append.rs`，沿用 Task 4 引入的 `LoopContinuationWaterfall`、`LoopContinuationInput`、`TestContext`、`publish_context`、`publish_sessions`。

**Files:**
- Test: `crates/core/plugins/execution-and-scheduling/agent-runtime/tests/loop_session_append.rs`

**Interfaces:**
- Consumes: Task 4 的 `LoopEngine::begin_continuation` 和 `LoopEngine::append_continuation_input`。
- Produces: 无新的接口。

- [ ] **Step 1: 写六个测试**

在 `tests/loop_session_append.rs` 末尾追加六个测试。它们使用 Task 4 引入的辅助函数`loop_with_session_backed_context`、`continue_once_with` 和 `request_texts`。

第一个测试：出错后的继续也带着追加输入进入重试那一轮的请求。模型第 1 次请求失败并报告用量，之后给出最终答复。

`TestModel` 的闭包收到的是 `Option<PrepareCallOptions>`，不是模型请求。模型请求（`AdapterCall`）要到 `prepared` 的闭包里才拿得到。

```rust
/// 模型请求出错后扩展要求继续并附带输入：追加输入进入重试那一轮的请求。
#[tokio::test]
async fn a_continuation_input_is_also_delivered_after_a_failed_turn() {
    let requests = Arc::new(Mutex::new(Vec::<Vec<String>>::new()));
    let seen = requests.clone();
    let model = TestModel({
        let failed = Arc::new(AtomicBool::new(true));
        move |_| {
            let (failed, seen) = (failed.clone(), seen.clone());
            let first = failed.swap(false, Ordering::SeqCst);
            Ok(prepared(move |call| {
                seen.lock().unwrap().push(request_texts(&call));
                if first {
                    let error = core_contracts::ModelFailure::from(
                        core_contracts::ErrorCategory::Internal,
                    )
                    .with_usage(Some(model_access_contracts::inference::ModelUsage::default()));
                    futures_util::stream::iter([Chunk::Finish(Err(error.into()))]).boxed()
                } else {
                    futures_util::stream::iter(text_chunks()).boxed()
                }
            }))
        }
    });
    let (plugin_ctx, _sessions) = loop_with_session_backed_context(model).await;
    continue_once_with(&plugin_ctx, Some("try again, the file exists now"));
    let handle = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap();

    let report = handle.run().await;

    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert_eq!(report.turns.len(), 2);
    // 第 1 轮必须确实出错了，否则这个测试与“正常结束后继续”的测试没有区别。
    assert!(!report.turns[0].succeeded, "the first turn failed");
    let requests = requests.lock().unwrap();
    let second = requests.last().expect("the retry request was made");
    assert!(
        second.iter().any(|text| text == "try again, the file exists now"),
        "the retry request carries the continuation input: {second:?}"
    );
}
```

第二个测试：追加输入写入会话失败时，运行以失败结束，报告中有一条续推阶段的错误。用会话替身的 `refuse_appends_after` 让追加输入那一次写入失败。`reasoning_and_text_model()` 的回复有一个思考块和两个正文块，每个内容块各写一条消息，所以追加输入之前写入了 4 条消息：用户输入、思考块、第一个正文块、第二个正文块。

```rust
/// 追加输入写入会话失败：记一条续推阶段的错误，运行以失败结束，不进入下一轮。
#[tokio::test]
async fn a_continuation_input_that_cannot_be_written_fails_the_run() {
    let (plugin_ctx, sessions) = loop_with_session_backed_context(reasoning_and_text_model()).await;
    continue_once_with(&plugin_ctx, Some("answer part two"));
    // 用户输入、思考块、两个正文块各写一条；第 5 条是追加输入，让它写入失败。
    sessions.refuse_appends_after(4);
    let handle = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap();

    let report = handle.run().await;

    assert_eq!(report.outcome, LoopOutcome::Failed);
    assert_eq!(report.turns.len(), 1, "no second turn is opened");
    // 写入失败之前已经写入会话的消息保持不变，这也说明被拒绝的是追加输入那一次写入。
    let written: Vec<String> = sessions.appended().iter().map(outline).collect();
    assert_eq!(
        written,
        ["User:text", "Assistant:thinking", "Assistant:text", "Assistant:text"],
        "the messages written before the failure are kept"
    );
    let continuation_errors: Vec<_> = report
        .errors
        .iter()
        .filter(|error| error.phase == ErrorPhase::Continuation)
        .collect();
    assert_eq!(continuation_errors.len(), 1, "{:?}", report.errors);
    assert_eq!(
        continuation_errors[0].reason,
        LoopErrorReason::ContinuationFailed
    );
}
```

如果这个测试失败，并且错误信息显示失败的是另一条消息（例如最后一个正文块没有写成），说明追加输入之前的写入条数不是 4。用 `sessions.appended()` 在运行结束后的条数核对实际写入了哪些消息，再调整 `refuse_appends_after` 的数字。

第三个测试：续推次数已用完时，扩展要求继续并附带输入，运行以“已停止”结束，追加输入不写入会话。

```rust
/// 续推次数已用完：扩展要求继续并附带输入时按预算停止，追加输入不写入会话。
#[tokio::test]
async fn a_continuation_input_is_not_written_when_the_continuation_budget_is_used_up() {
    let (plugin_ctx, sessions) = loop_with_session_backed_context(reasoning_and_text_model()).await;
    continue_once_with(&plugin_ctx, Some("answer part two"));
    let handle = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .with_limits(LoopLimits {
            max_continuations: Some(0),
            ..Default::default()
        })
        .create(input())
        .unwrap();

    let report = handle.run().await;

    assert_eq!(report.outcome, LoopOutcome::Stopped);
    assert_eq!(report.stop_reason, Some(StopReason::MaxContinuations));
    assert_eq!(report.turns.len(), 1);
    // 追加输入之前写入了 4 条消息：用户输入、思考块、两个正文块。续推次数用完时不再写入任何消息。
    assert_eq!(sessions.appended().len(), 4);
}
```

`ErrorPhase`、`LoopErrorReason`、`LoopLimits` 和 `StopReason` 都在 `agent_runtime_contracts::execution_and_scheduling` 里，文件顶部的 `use agent_runtime_contracts::execution_and_scheduling::*` 已经引入它们。

第四个测试：监听器要求继续但没有设置 `input` 时，不写入会话，但仍然进入下一轮。

```rust
/// 监听器要求继续但没有附带输入：不写入会话，仍然进入下一轮。
#[tokio::test]
async fn a_continuation_without_input_is_not_written() {
    let (plugin_ctx, sessions) = loop_with_session_backed_context(reasoning_and_text_model()).await;
    continue_once_with(&plugin_ctx, None);
    let handle = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap();

    let report = handle.run().await;

    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert_eq!(report.turns.len(), 2);
    // 没有附带输入时不写入消息：两轮各写入用户输入或模型回复，共 7 条（第 1 轮 4 条，第 2 轮 3 条）。
    assert_eq!(sessions.appended().len(), 7);
}
```

第五个测试：模型正常结束的轮次上，续推 waterfall 自己出错。这时运行以“完成”结束，不写续推记录，报告中有一条续推阶段的错误。

```rust
/// 正常结束的轮次上续推 waterfall 自己出错：按不继续处理，运行完成，不写续推记录。
#[tokio::test]
async fn a_continuation_waterfall_error_after_a_final_answer_still_completes() {
    let (plugin_ctx, _sessions) = loop_with_session_backed_context(reasoning_and_text_model()).await;
    plugin_ctx
        .on::<LoopContinuationWaterfall>(Listener::around(|_, _, _| {
            Box::pin(async { Err(CallbackError::new("continuation failed")) })
        }))
        .unwrap();
    let handle = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap();

    let report = handle.run().await;

    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert_eq!(report.turns.len(), 1);
    assert!(
        report.continuation_history.is_empty(),
        "a failed waterfall forms no decision, so nothing is recorded"
    );
    let continuation_errors: Vec<_> = report
        .errors
        .iter()
        .filter(|error| error.phase == ErrorPhase::Continuation)
        .collect();
    assert_eq!(continuation_errors.len(), 1, "{:?}", report.errors);
    assert_eq!(
        continuation_errors[0].reason,
        LoopErrorReason::ContinuationFailed
    );
}
```

`CallbackError` 需要加到文件顶部的 `use cordis_plugin_sdk::{...}` 里。

第六个测试：没有会话服务时，追加输入只留在本次运行内，第 2 轮的请求仍然带着它。宿主只提供模型服务，不提供会话服务，所以用 `loop_services::model_context` 装配宿主，不调用 `attach_sessions`。没有会话服务时，请求由首轮的消息快照和本次运行产生的消息组成，追加输入作为一条独立的用户消息接在后面。

```rust
/// 没有会话服务时追加输入只留在本次运行内：第 2 轮的请求仍然带着这段文字。
#[tokio::test]
async fn a_continuation_input_without_a_session_service_stays_inside_the_run() {
    let requests = Arc::new(Mutex::new(Vec::<Vec<String>>::new()));
    let seen = requests.clone();
    let model = TestModel(move |_| {
        let seen = seen.clone();
        Ok(prepared(move |call| {
            seen.lock().unwrap().push(request_texts(&call));
            futures_util::stream::iter(text_chunks()).boxed()
        }))
    });
    let (_runtime, plugin_ctx) = loop_services::model_context(model).await;
    continue_once_with(&plugin_ctx, Some("answer part two"));
    let report = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap()
        .run()
        .await;

    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert_eq!(report.turns.len(), 2);
    let requests = requests.lock().unwrap();
    let second = requests.last().expect("the second request was made");
    // 追加输入是一条独立的用户消息，排在本次运行已经产生的消息之后：用户输入、第 1 轮的模型回复。
    assert_eq!(
        second.as_slice(),
        ["save an artifact", "done", "answer part two"],
        "the continuation input follows the messages of this run"
    );
}
```

- [ ] **Step 2: 运行这六个测试**

```bash
cd D:/Projects/tmp/CodeAgentCore
CARGO_TARGET_DIR=D:/Projects/tmp/CodeAgentCore/target-continuation cargo test -p codeagent-plugin-agent-runtime --test loop_session_append continuation 2>&1 | tail -30
```

Expected: 全部通过。这些测试验证的是 Task 4 已经实现的代码，所以第一次运行就应该通过。如果有测试失败，说明 Task 4 的实现与设计稿不符：对照设计稿 2.4、3.2 和 3.4 修改 `engine.rs` 或 `continuation_input.rs`，然后重新运行。

- [ ] **Step 3: 运行整个包的测试，确认没有回归**

```bash
cd D:/Projects/tmp/CodeAgentCore
CARGO_TARGET_DIR=D:/Projects/tmp/CodeAgentCore/target-continuation cargo test -p codeagent-plugin-agent-runtime --no-fail-fast 2>&1 | tail -40
```

Expected: 全部通过。如果 `v1` 模块里有单元测试失败，记下失败的测试名并继续；这些失败与本次改动无关时，在提交信息的“潜在影响与风险”里写明。

- [ ] **Step 4: 提交**

提交信息文件 `tmp/commit-msg.txt`：

```
[Feature] 补充追加输入在出错重试、写入失败和续推次数用完时的测试

# 自测与验证
- *类型：* [ ] Bug [x] Feature [ ] Doc [ ] Other:
- *验证方式：* [ ] 单元测试  [x] 集成测试  [ ] 本地联调/手工验证  [ ] 无需代码测试
- *覆盖场景：* 出错后的继续带着追加输入进入重试那一轮的请求；追加输入写入失败时运行以失败结束并记一条续推阶段的错误，已写入的消息保持不变；续推次数用完时按预算停止，追加输入不写入；不附带输入时不写入消息但仍然进入下一轮；正常结束的轮次上续推 waterfall 自身出错时运行完成，不写续推记录；没有会话服务时追加输入只留在本次运行内，排在本次运行已产生的消息之后，并进入下一轮的请求。
- *异常/边界检查：* 写入失败时不进入下一轮。
- *潜在影响与风险：* 只增加测试，不改变行为。
- *验证截图：* 无

# 关联信息
- *Refs / Closes：*
```

```bash
cd D:/Projects/tmp/CodeAgentCore
python -B scripts/check_test_layout.py
python -B scripts/check_commit_message.py tmp/commit-msg.txt
git add crates/core/plugins/execution-and-scheduling/agent-runtime/tests/loop_session_append.rs
git commit -F tmp/commit-msg.txt
rm tmp/commit-msg.txt
```

---

### Task 6: 终止说明标记为静音

**Files:**
- Modify: `crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/session_append_invoke.rs`（`interruption_message`）
- Test: `crates/core/plugins/execution-and-scheduling/agent-runtime/tests/unit/v2/loop_runtime/session_messages.rs`
- Test: `crates/core/plugins/execution-and-scheduling/agent-runtime/tests/loop_tool_batch.rs`（一条断言的预期随之改变）

**Interfaces:**
- Consumes: 无。
- Produces: `interruption_message()` 返回的消息 `is_mute` 为真。签名不变。

会话插件已有测试 `a_muted_message_does_not_emit_message_created`（`crates/core/plugins/context-management/session-management/tests/codeagent_session.rs`），它证明带 `is_mute` 的消息不发布消息事件。终止说明的静音依赖这个已有的保证，本任务不重复验证。

- [ ] **Step 1: 修改单元测试，确认它失败**

修改 `tests/unit/v2/loop_runtime/session_messages.rs`。把测试 `interruption_notice_is_a_synthesized_user_message_marked_for_clients` 改名为 `interruption_notice_is_a_muted_synthetic_user_message`，把它的文档注释改为“终止说明是一条合成的用户消息：会落盘、不推送给客户端，并带有 `agentInterrupted` 标记”，并把这一条断言：

```rust
    assert!(!message.is_mute, "the client receives it");
```

改为：

```rust
    assert!(
        message.is_mute,
        "the session service does not announce it to clients"
    );
```

- [ ] **Step 2: 运行单元测试，确认它失败**

```bash
cd D:/Projects/tmp/CodeAgentCore
CARGO_TARGET_DIR=D:/Projects/tmp/CodeAgentCore/target-continuation cargo test -p codeagent-plugin-agent-runtime --lib session_messages 2>&1 | tail -20
```

Expected: 失败，原因是 `is_mute` 为假，而测试期望为真。

- [ ] **Step 3: 修改 `interruption_message`**

在 `session_append_invoke.rs` 的 `interruption_message` 里，`message.synthesized = true;` 之后加上：

```rust
    // 终止说明只给模型看：会话服务不发布它的消息事件，客户端不会实时收到它。
    message.is_mute = true;
```

把这个函数的文档注释里的“`meta` 供客户端和导出识别”改为“`meta` 供导出和读取会话历史的一方识别”。

- [ ] **Step 4: 运行相关测试，确认通过**

```bash
cd D:/Projects/tmp/CodeAgentCore
CARGO_TARGET_DIR=D:/Projects/tmp/CodeAgentCore/target-continuation cargo test -p codeagent-plugin-agent-runtime --lib session_messages 2>&1 | tail -20
CARGO_TARGET_DIR=D:/Projects/tmp/CodeAgentCore/target-continuation cargo test -p codeagent-plugin-agent-runtime --test loop_session_append 2>&1 | tail -20
CARGO_TARGET_DIR=D:/Projects/tmp/CodeAgentCore/target-continuation cargo test -p codeagent-plugin-agent-runtime --test loop_tool_batch 2>&1 | tail -20
```

`loop_tool_batch.rs` 里有一个测试断言终止说明不静音，它的预期要随本次改动改变。把这条断言：

```rust
    assert!(notice.synthesized && notice.is_persist && !notice.is_mute);
```

改为：

```rust
    assert!(notice.synthesized && notice.is_persist && notice.is_mute);
```

运行上面三条命令。Expected: 全部通过。`loop_session_append.rs` 里检查终止说明的测试通过会话替身读取消息，不依赖消息事件，不需要修改。

- [ ] **Step 5: 提交**

提交信息文件 `tmp/commit-msg.txt`：

```
[Feature] 中止时的终止说明不再推送给客户端

# 自测与验证
- *类型：* [ ] Bug [x] Feature [ ] Doc [ ] Other:
- *验证方式：* [x] 单元测试  [x] 集成测试  [ ] 本地联调/手工验证  [ ] 无需代码测试
- *覆盖场景：* 运行被中止时写入的终止说明带静音标记；模型在下一次请求里仍然能看到它；会话记录里仍然有它。
- *异常/边界检查：* 中止发生在模型生成期间、工具执行期间、结算期间和两轮之间时，终止说明仍然只写一条。
- *潜在影响与风险：* 客户端不再实时收到终止说明这条消息。运行被中止仍然通过运行结束的事件通知客户端。终止说明仍会出现在历史消息接口返回的消息列表里。
- *验证截图：* 无

# 关联信息
- *Refs / Closes：*
```

```bash
cd D:/Projects/tmp/CodeAgentCore
rustfmt --check --edition 2024 crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/session_append_invoke.rs
rustfmt --check --edition 2024 crates/core/plugins/execution-and-scheduling/agent-runtime/tests/unit/v2/loop_runtime/session_messages.rs
rustfmt --check --edition 2024 crates/core/plugins/execution-and-scheduling/agent-runtime/tests/loop_tool_batch.rs
python -B scripts/check_commit_message.py tmp/commit-msg.txt
git add crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/session_append_invoke.rs crates/core/plugins/execution-and-scheduling/agent-runtime/tests/unit/v2/loop_runtime/session_messages.rs crates/core/plugins/execution-and-scheduling/agent-runtime/tests/loop_tool_batch.rs
git commit -F tmp/commit-msg.txt
rm tmp/commit-msg.txt
```

---

### Task 7: 同步设计文档

设计稿第 10 节列出了被取代的规则和它们所在的文档。本任务按那张表逐处修改，并把设计稿本身纳入设计文档的索引。所有文档都在本仓的 `docs/execution-and-scheduling/` 下。

**Files:**
- Modify: `docs/execution-and-scheduling/agent-loop-design.md`
- Modify: `docs/execution-and-scheduling/agent-loop/10-stop-logic-design.md`
- Modify: `docs/execution-and-scheduling/agent-loop/11-abort-design.md`
- Modify: `docs/execution-and-scheduling/agent-loop/05-settlement-and-continuation.md`
- Modify: `docs/execution-and-scheduling/agent-loop/03-turn-and-phases.md`
- Modify: `docs/execution-and-scheduling/agent-loop/08-report-and-invariants.md`
- Modify: `docs/execution-and-scheduling/agent-loop/04-phase-protocol.md`
- Modify: `docs/execution-and-scheduling/agent-loop/02-state-and-context.md`
- Modify: `docs/execution-and-scheduling/agent-runtime-events.md`
- Modify: `docs/superpowers/specs/2026-12-09-continuation-strategy-design.md`

**Interfaces:**
- Consumes: Task 2 到 Task 6 实现的行为。
- Produces: 无代码接口。

- [ ] **Step 1: 把本设计加入设计文档的索引**

`agent-loop-design.md` 里有一张“后续的设计”表，列出了停止逻辑重设计和中止重设计。在这张表里加一行：

```markdown
| 续推策略设计 | [续推策略设计：停止前询问扩展](../superpowers/specs/2026-12-09-continuation-strategy-design.md) | 已实现 |
```

表上方那句“下面两份是后续的设计”改为“下面三份是后续的设计”。

- [ ] **Step 2: 修改 `10-stop-logic-design.md`**

按设计稿第 10 节的表修改下面几处：

- 2.1 表格里“模型没有工具调用”一行：结果从“完成”改为“询问扩展，扩展不要求继续时为完成”，判定方从“引擎”改为“扩展”。
- 2.2 的检查列表：把第 4 条“本轮有错误”拆成两条。第一条是“本轮有错误，且本轮是对同一个错误的重试：停止，结果为失败，不询问扩展”。第二条是“本轮有错误：调用续推 waterfall，扩展要求继续且续推次数没用完时进入下一轮，否则以失败结束”。把第 5 条“没有工具调用”改为“调用续推 waterfall：扩展要求继续且续推次数没用完时进入下一轮，否则停止，结果为完成”。
- 2.3 第一条“续推 waterfall 只在本轮有错误时调用”改为“续推 waterfall 在本轮有错误、或模型没有工具调用时调用。有工具调用的轮次不调用”。
- 2.3 第二条“续推记录只记录扩展实际做过的决定”改为“每次询问扩展都写一条续推记录。因工具调用进入下一轮的轮次不写续推记录”。
- 5.2 中“续推记录只记录扩展实际做过的决定，所以只有调用过续推 waterfall 的轮次才有记录”这一段：改为“每次询问扩展都写一条续推记录，不论扩展是否要求继续。记录中的‘已进入下一轮’标记在扩展要求继续且引擎确实开启了下一轮时为真”。
- 第 7 节验收表里的这两行：
  - “模型没有工具调用”一行，预期从“运行结果为‘完成’，不调用续推 waterfall”改为“调用一次续推 waterfall；扩展不要求继续时运行结果为‘完成’，答复为最后一轮的模型文本”。
  - “模型返回工具调用”的两行不变。
- 文件开头状态行里的日期和说明不变。在它的下方加一句：“2.1、2.2、2.3 和 5.2 里关于续推的规则已由续推策略设计取代。”

- [ ] **Step 3: 修改 `11-abort-design.md`**

- 4.4 节表格里 `is_mute` 一行：取值从“否”改为“是”，说明从“客户端会收到这条消息”改为“会话服务不发布这条消息的事件，客户端不会实时收到”。
- 同一张表格里 `meta` 一行的说明“供客户端和导出识别”改为“供导出和读取会话历史的一方识别”。终止说明静音之后，客户端不再实时收到这条消息，原来的说法不再成立；代码里 `interruption_message` 的注释已经用了同样的说法。
- “影响与已知事项”一节里“客户端会收到终止说明这条消息，如何展示由客户端决定，本次不改客户端”这一条，改为两条：
  - “客户端不会实时收到终止说明这条消息。运行被中止仍然通过运行结束的事件通知客户端，其中带有‘被中断’的结果。”
  - “终止说明仍然写入会话并落盘。历史消息接口返回会话的完整消息列表，不区分静音的消息，所以客户端加载会话历史时仍然会看到它。”
- 6.2 节 e2e 用例里“会话末尾依次是工具结果和终止说明”这一条不变，它描述的是会话内容，仍然成立。

- [ ] **Step 4: 修改其余章节文件**

`05-settlement-and-continuation.md`：

- 开头“已被取代的规则”那一段的末句“只有出错的轮次才调用 Continuation Waterfall”改为“出错的轮次和模型没有工具调用的轮次才调用 Continuation Waterfall”，并在段末补一句“续推 waterfall 的调用时机和追加输入见续推策略设计”。
- 第 9 章“中止后的终止说明”一段里的“落盘，不静音”改为“落盘，静音（`is_mute` 为真，不推送给客户端）”。
- “Abort、硬停止和 Finalize 失败优先于 `is_continue = true`。LoopEngine 在 Turn End 后记录 `continue_reason` 和 `source`，再根据 `is_continue` 与运行限制决定是否开启下一 Turn。”一句改为“Abort、硬停止和 Finalize 失败优先于 `is_continue = true`。LoopEngine 在每次询问扩展之后写一条续推记录，再根据 `is_continue` 与运行限制决定是否开启下一 Turn；扩展要求继续并附带追加输入时，先把追加输入写入会话，再开启下一 Turn。”
- “Continuation Waterfall 在 Turn End 后根据 TurnReport 返回 `ContinuationResult`，LoopEngine 根据 `is_continue` 决定是否再次执行 Context Assembly。”一句改为“Continuation Waterfall 在 Turn End 后根据 TurnReport 返回 `ContinuationResult`，LoopEngine 根据 `is_continue` 决定是否再次执行 Context Assembly；要求继续并附带追加输入时，追加输入作为一条用户消息进入下一轮的请求。”
- “LoopEngine 将每次 Waterfall 返回的结果追加到 `continuation_history`”一句改为“LoopEngine 在每次询问扩展之后向 `continuation_history` 追加一条记录，不论是否要求继续；没有宿主上下文、没有调用 Waterfall 的运行也写一条不继续的记录。续推 Waterfall 自身出错时没有形成决定，不写记录”。

`03-turn-and-phases.md`，Turn End 一节的第 4 步：“运行仍允许续推时调用 `ContinuationWaterfall`，根据本轮报告判断是否开启下一 Turn”改为“本轮出错，或模型没有工具调用时调用 `ContinuationWaterfall`，根据扩展的回答判断是否开启下一 Turn；有工具调用时直接开启下一 Turn”。

`08-report-and-invariants.md`：

- 结果映射里的“达到预算、没有续推请求或收到内部停止请求时为 `Stopped`”改为“达到预算或收到内部停止请求时为 `Stopped`。模型没有工具调用且扩展不要求继续时为 `Completed`。出错且扩展不要求继续时为 `Failed`”。
- 不变量 11 改为“Continuation Waterfall 只在本轮出错或模型没有工具调用时调用，LoopEngine 根据扩展是否要求继续以及续推次数决定是否开启下一 Turn”。
- 文件开头“已被取代的规则”那一段里提到不变量 11 已被取代，这句话保持不变。

`04-phase-protocol.md` 第 105 行：“下一 Turn 是否开启由 Turn End 后的 Continuation Waterfall 和 LoopEngine 决定”改为“下一 Turn 是否开启由 LoopEngine 决定：有工具调用时直接开启；本轮出错或模型没有工具调用时，先由 Continuation Waterfall 询问扩展”。

`02-state-and-context.md` 里 `continuation_history` 字段的说明，从“保存每轮 Waterfall 返回的 `ContinuationResult`、对应 TurnId 和最终是否开启下一 Turn”改为“保存每次询问扩展得到的续推决定、对应的 TurnId 和最终是否开启下一 Turn。有工具调用的轮次不询问，没有记录”。

`agent-runtime-events.md` 4.2 表格里 `agent-runtime/loop.continuation` 一行，触发时机从“轮次结算后询问是否开启下一轮”改为“轮次结算后，本轮出错或模型没有工具调用时询问是否开启下一轮”。

- [ ] **Step 5: 更新设计稿的状态，并更正设计稿里两处与实现不符的说法**

`docs/superpowers/specs/2026-12-09-continuation-strategy-design.md` 开头的状态行从“待实现”改为“已实现（2026-12-10）”。

设计稿里有两处说法在实现时发现与实际不符，一并更正：

- 2.4 节末句“出错后的继续和正常结束后的继续使用同一个计数。有工具调用的轮次进入下一轮不经过这里，不占续推次数。”与现有实现不符：`max_continuations` 统计的是第一轮之后开启的轮数，不区分开启的原因（见 `06-stopping-and-limits.md` 第 13 章），这次改动没有改变这个计数方式。把这两句改为：“出错后的继续和正常结束后的继续使用同一个计数。续推次数按第一轮之后开启的轮数累计，不区分开启的原因：模型返回工具调用而开启的轮次、出错后重试的轮次和扩展要求继续而开启的轮次都计入。这次改动没有改变这个计数方式。”
- 第 6 节“约束”第一条里“分支从本仓 `origin/master` 锁定的契约提交 `34640cd` 新建，这样打补丁期间本仓编译的契约只多出这一个字段”与实际不符：分支是从契约仓远端最新的 `origin/master` 新建的，比本仓锁定的提交新，多出一个向后兼容的可选字段。把这一句改为“分支从契约仓远端最新的 `origin/master` 新建。本仓通过 `.cargo/config.toml` 里临时的 `[patch]` 指向本地契约检出；它比本仓锁定的契约提交新，多出的改动是向后兼容的可选字段。”

- [ ] **Step 6: 检查文档里是否还有与实现不符的旧说法**

```bash
cd D:/Projects/tmp/CodeAgentCore
git grep -n -e "只有出错的轮次才调用" -e "只在报错后判断是否重试" -e "不静音" -e "客户端会收到这条消息" -e "不占续推次数" -e "供客户端和导出识别" -- docs/execution-and-scheduling docs/superpowers/specs/2026-12-09-continuation-strategy-design.md
```

Expected: 只命中设计稿第 10 节“被取代的内容”一栏里的引用，那一栏记录的正是被改掉的旧说法，应当保留。如果还有别的输出，对照设计稿判断那句话是否应该修改。

这次搜索不包含实现计划 `docs/superpowers/plans/2026-12-09-continuation-strategy.md`：计划里描述“把某个旧说法改为新说法”时会引用旧说法，那些引用是正常的。

- [ ] **Step 7: 提交**

提交信息文件 `tmp/commit-msg.txt`：

```
[Doc] 同步续推策略和终止说明静音的设计文档

# 自测与验证
- *类型：* [ ] Bug [ ] Feature [x] Doc [ ] Other:
- *验证方式：* [ ] 单元测试  [ ] 集成测试  [ ] 本地联调/手工验证  [x] 无需代码测试
- *覆盖场景：* 停止逻辑重设计、中止重设计和各章节里关于续推时机、续推记录和终止说明静音的描述；设计文档的索引。
- *异常/边界检查：* 搜索文档中残留的旧说法，确认没有遗漏。
- *潜在影响与风险：* 只改文档，不影响代码。
- *验证截图：* 无

# 关联信息
- *Refs / Closes：*
```

```bash
cd D:/Projects/tmp/CodeAgentCore
python -B scripts/check_commit_message.py tmp/commit-msg.txt
git add docs/execution-and-scheduling/agent-loop-design.md docs/execution-and-scheduling/agent-loop/10-stop-logic-design.md docs/execution-and-scheduling/agent-loop/11-abort-design.md docs/execution-and-scheduling/agent-loop/05-settlement-and-continuation.md docs/execution-and-scheduling/agent-loop/03-turn-and-phases.md docs/execution-and-scheduling/agent-loop/08-report-and-invariants.md docs/execution-and-scheduling/agent-loop/04-phase-protocol.md docs/execution-and-scheduling/agent-loop/02-state-and-context.md docs/execution-and-scheduling/agent-runtime-events.md docs/superpowers/specs/2026-12-09-continuation-strategy-design.md
git commit -F tmp/commit-msg.txt
rm tmp/commit-msg.txt
```

---

### Task 8: 更新 hook 兼容说明

**Files:**
- Modify: `crates/core/plugins/tools-and-extensions/hook-management/event-compatibility.zh.md`

**Interfaces:**
- Consumes: 无。
- Produces: 无代码接口。只改这份说明的文字。

- [ ] **Step 1: 修改 Stop 一行**

表格里 Stop 一行的“缺失”一栏现在写的是续推 waterfall 只在报错后判断是否重试，不能表达正常 Stop。把这一栏改为：

```markdown
`agent-runtime/loop.continuation` 现在在本轮出错或模型没有工具调用时调用。Stop hook 可以接在它上面：返回 `is_continue = true` 表示要求继续，`input` 是交给下一轮模型请求的文字。尚未接入：hook-management 还没有监听这个 waterfall。
```

同一行“接入状态”一栏从“缺少业务挂点”改为“挂点已具备，待接入”。

- [ ] **Step 2: 修改“新增 `StopDecisionWaterfall`”一行**

“各业务 crate 需提供的能力建议”一节的表格里，这一行建议新增一个停止决策 waterfall。现在不再新增，改为使用续推 waterfall。把这一行整行替换为：

```markdown
| 使用 `agent-runtime/loop.continuation` | waterfall（已有） | Stop | `executeStopHooks` 返回 `decision: continue/block` | 不再新增 `StopDecisionWaterfall`。续推 waterfall 在模型没有工具调用时也会调用，Stop hook 的 `continue` 对应返回 `is_continue = true`，`block` 对应返回 `is_continue = false`；`continue` 附带的文字通过 `Continuation.input` 交给下一轮的模型请求。 | 需要接入：在续推 waterfall 上注册监听器，执行 Stop hook 并转换它的决定。连续续推的计数与运行时不设上限的关系需要在接入时决定。 |
```

同一节末尾的“待实现与待联调的 crate 能力清单”表格里，`codeagent-plugin-agent-runtime` 一行的第一项是“① `StopDecisionWaterfall`（正常停止前决策，需消费返回值 continue/block）”。把这一项改为“① 接入 `agent-runtime/loop.continuation`（已有 waterfall，需消费返回值 `is_continue` 和 `input`）”。

- [ ] **Step 2 之后：修改“Stop 阻断计数”一节里的挂点名称**

“hook-management 兼容实现”一节下的“Stop 阻断计数（兼容 3.x 连续 8 次强制放行）”里，“hook-management 实现”一行两次把挂点叫作 `StopDecisionWaterfall`，并写明“Agent Runtime 只需提供 `StopDecisionWaterfall` 挂点”。上一步已经不再新增这个 waterfall，这里的挂点是续推 waterfall `agent-runtime/loop.continuation`。

把这一行里两处 `StopDecisionWaterfall` 都改为 `agent-runtime/loop.continuation`，并把加粗的那一句改为“**Agent Runtime 已提供这个挂点，不需要改 `StopState`，不需要感知阻断计数逻辑。**”

这一节描述的计数规则（连续 8 次要求继续后，第 9 次强制放行）是 hook-management 现有的行为，这次不改。在这一节的表格下方补一句：“续推 waterfall 在模型没有工具调用的每一轮都会询问，所以 Stop hook 要求继续时，这个计数会逐次累加。运行时不为续推设置次数上限；保留、调整还是去掉这个 8 次的上限，在接入 Stop hook 时决定。”

- [ ] **Step 3: 修改“Agent Loop”验收结论**

“当前验收结论”表格里“Agent Loop”一行的结论，“正常 Stop……尚未形成完整生产链路”这部分改为“正常 Stop 的挂点已具备（续推 waterfall 在模型没有工具调用时调用），hook-management 尚未接入”。这一行里关于用户输入提交、真实工具执行和后置上下文消费的部分不变。

- [ ] **Step 4: 提交**

提交信息文件 `tmp/commit-msg.txt`：

```
[Doc] hook 兼容说明改为使用续推 waterfall 接入 Stop hook

# 自测与验证
- *类型：* [ ] Bug [ ] Feature [x] Doc [ ] Other:
- *验证方式：* [ ] 单元测试  [ ] 集成测试  [ ] 本地联调/手工验证  [x] 无需代码测试
- *覆盖场景：* Stop 一行的接入状态；停止决策 waterfall 的建议改为使用已有的续推 waterfall；Stop 阻断计数一节里的挂点名称；Agent Loop 的验收结论。
- *异常/边界检查：* 搜索说明里是否还有提到 `StopDecisionWaterfall` 的地方，确认都已改为续推 waterfall。
- *潜在影响与风险：* 只改说明文档，不影响代码。
- *验证截图：* 无

# 关联信息
- *Refs / Closes：*
```

```bash
cd D:/Projects/tmp/CodeAgentCore
grep -n "StopDecisionWaterfall" crates/core/plugins/tools-and-extensions/hook-management/event-compatibility.zh.md
python -B scripts/check_commit_message.py tmp/commit-msg.txt
git add crates/core/plugins/tools-and-extensions/hook-management/event-compatibility.zh.md
git commit -F tmp/commit-msg.txt
rm tmp/commit-msg.txt
```

Expected: 搜索只命中一处，即“不再新增 `StopDecisionWaterfall`”这一句。它说明的正是这个 waterfall 不再新增，应当保留。如果还有别的输出，对照上面的步骤检查是否漏改。其余检查通过，提交成功。

---

### Task 9: 修改中止类端到端用例的通过标准

终止说明静音之后，事件流里不再有这条消息，中止类用例现在的通过标准第 5 条不再成立。本任务把它改为通过历史消息接口检查。`e2e` 是独立的 git 仓库，在它自己的 `main` 分支上提交。

**Files:**
- Modify: `e2e/run_e2e.py`（独立的 git 仓库）
- Modify: `e2e/README.md`（独立的 git 仓库）

**Interfaces:**
- Consumes: Task 6 的行为：终止说明带 `is_mute`，不发布消息事件，但仍在会话的消息列表里。
- Produces: 驱动脚本里新的检查函数 `_interruption_notice_is_last_in_history(run)`，取代 `_interruption_notice_is_last(run)`。

- [ ] **Step 1: 修改驱动脚本**

在 `e2e/run_e2e.py` 里，把 `_interruption_notice_is_last` 整个函数替换为下面的函数。它通过历史消息接口读取会话的消息列表，检查最后一条消息的正文是终止说明。

```python
def _interruption_notice_is_last_in_history(run):
    """(True, why) when the interruption notice is the last message of the aborted session.

    The notice is muted: the session service does not announce it, so it is not in the
    event stream. It is still written to the session, so read the session's messages
    and require the notice to be the last one.
    """
    status, body = call("GET", "/api/v2/session/%s/message" % run.session)
    if status != 200:
        return False, "the session messages could not be read (HTTP %s)" % status
    messages = (body or {}).get("data") or []
    if not messages:
        return False, "the session has no messages after the aborted run"
    last = messages[-1]
    text = json.dumps(last, ensure_ascii=False)
    if "[Request interrupted by user]" not in text:
        return False, "the interruption notice is not in the session history"
    return True, "the interruption notice is the last message of the session"
```

`_check_abort` 里调用 `_interruption_notice_is_last(run)` 的那一行改为调用 `_interruption_notice_is_last_in_history(run)`。函数的文档注释里补一句：终止说明不再推送给客户端，改为读取会话历史检查。

`call` 是这个文件里已有的发请求函数，`run.session` 是这个用例的会话 ID，两者都已经在使用。历史消息接口返回的正文是 `{"data": [...], "cursor": {...}}`，`data` 里的每条消息是 `info` 加 `parts`。用 `json.dumps` 把整条消息转成文字再查找终止说明，不需要知道正文在哪个字段。

- [ ] **Step 2: 修改 README 里的通过标准**

`e2e/README.md` 里“中止类用例的判定”一节的第 5 条，从：

```markdown
5. 运行结束后，会话里最后一条消息是终止说明：客户端收到了 `[Request interrupted by user]`，并且它排在所有被取消的工具结果之后。
```

改为：

```markdown
5. 运行结束后，会话里最后一条消息是终止说明。脚本通过历史消息接口（`GET /api/v2/session/{会话ID}/message`）读取会话的消息列表，检查最后一条消息的正文是 `[Request interrupted by user]`。终止说明带有静音标记，服务端不推送它的消息事件，所以事件流里没有它。
```

同一节里“结果是否可信”的第一条写的是“判定只使用事件流里的事件和它们到达的时间”。在它后面补一句：“第 5 条是例外，它读取会话的历史消息。”

- [ ] **Step 3: 运行中止类用例**

先关闭之前启动的服务，再启动服务，然后运行中止类用例：

```bash
cd D:/Projects/tmp/CodeAgentCore
cargo dev serve --port 8765 --token 1
```

另开一个终端：

```bash
cd D:/Projects/tmp/CodeAgentCore
python -I e2e/run_e2e.py --case 06
python -I e2e/run_e2e.py --case 09
python -I e2e/run_e2e.py --case 11
```

Expected: 三个用例都报告 `PASS`。用例 06 在工具调用期间中止，会话里终止说明排在被取消的工具结果之后；用例 09 在模型生成期间中止，会话里没有工具结果；用例 11 在中止之后继续使用同一个会话，通过标准在第 1 次运行结束时检查。

如果某个用例因为模型没有按提示词行事而失败（脚本会说明原因，例如没有工具调用），重新运行一次。

用例 11 的 `_check_11` 只判断被中止的第 1 次运行，这时会话里还没有第 2 次运行的消息，所以“最后一条消息是终止说明”成立。

- [ ] **Step 4: 在 `e2e` 仓库里提交**

```bash
cd D:/Projects/tmp/CodeAgentCore/e2e
git status --short
git add run_e2e.py README.md
git commit -m "Check the interruption notice through the session history

The notice is muted since the loop marks it is_mute, so it no longer appears
in the event stream. Read the session's messages instead and require the
notice to be the last one."
git log --oneline -1
```

Expected: 提交成功。`e2e` 仓库不推送。

---

### Task 10: 收尾检查

**Files:**
- 无新的改动。必要时修改前面任务遗漏的地方。

**Interfaces:**
- Consumes: Task 0 到 Task 9 的全部改动。
- Produces: 无。

- [ ] **Step 1: 运行改动的包的全部测试**

```bash
cd D:/Projects/tmp/CodeAgentCore
CARGO_TARGET_DIR=D:/Projects/tmp/CodeAgentCore/target-continuation cargo test -p codeagent-plugin-agent-runtime --no-fail-fast 2>&1 | tail -40
```

Expected: 测试全部通过。早期在这台机器上记录过 `v1` 模块里几个单元测试失败，它们在这次改动的基线上已经不再出现（Task 2 和 Task 5 运行整个包时全部通过）。如果出现失败，回到对应的任务修正。

- [ ] **Step 2: 运行仓库的检查脚本**

```bash
cd D:/Projects/tmp/CodeAgentCore
python -B scripts/check_test_layout.py
python -B scripts/check_plugin_boundaries.py
```

Expected: 两个脚本都通过，输出里没有违规项。

- [ ] **Step 3: 检查工作区**

```bash
cd D:/Projects/tmp/CodeAgentCore
git status --short
git log --oneline origin/master..HEAD
cd D:/Projects/tmp/CodeAgentContracts
git status --short
git log --oneline e89da3c..HEAD
```

Expected: 本仓的分支上有一个文档提交（设计稿和实现计划）、五个功能提交（Task 2 到 Task 6）和两个文档提交（Task 7、Task 8），共八个提交；其中 Task 7 和 Task 8 的先后顺序取决于哪个先完成。工作区里有四个已修改但有意不提交的文件：`.cargo/config.toml`（本地契约补丁）、`Cargo.lock` 和 `examples/plugins/tools/uppercase-wasi/guest/Cargo.lock`（补丁带来的变化）、`docs/superpowers/plans/2026-12-09-continuation-strategy.md`（执行计划时更正的内容，随 Task 7 或 Task 8 的文档提交一并提交，见下一步）。其余是用户原有的未跟踪文件。契约仓的分支上有 Task 1 的一个提交，工作区干净。两个仓库都没有推送，用 `git branch -r --contains HEAD` 确认输出为空。

- [ ] **Step 4: 提交实现计划的更正**

执行计划的过程中，计划文件 `docs/superpowers/plans/2026-12-09-continuation-strategy.md` 有多处更正（任务预期与实际不符的地方、补充的测试和文档修改）。把它们作为一次文档提交，提交信息文件 `tmp/continuation-work/commit-msg.txt`：

```
[Doc] 更正续推策略实现计划中与实际不符的步骤

# 自测与验证
- *类型：* [ ] Bug [ ] Feature [x] Doc [ ] Other:
- *验证方式：* [ ] 单元测试  [ ] 集成测试  [ ] 本地联调/手工验证  [x] 无需代码测试
- *覆盖场景：* 执行过程中更正的计划步骤：受影响的集成测试的预期、测试辅助函数的重构、写入失败测试的消息条数、补充的测试和文档修改、格式检查命令的参数。
- *异常/边界检查：* 无。
- *潜在影响与风险：* 只改实现计划文档，不影响代码。
- *验证截图：* 无

# 关联信息
- *Refs / Closes：*
```

```bash
cd D:/Projects/tmp/CodeAgentCore
python -B scripts/check_test_layout.py
python -B scripts/check_plugin_boundaries.py
python -B scripts/check_commit_message.py tmp/continuation-work/commit-msg.txt
git add docs/superpowers/plans/2026-12-09-continuation-strategy.md
git diff --cached --name-only
git commit -F tmp/continuation-work/commit-msg.txt
rm tmp/continuation-work/commit-msg.txt
```

Expected: 暂存区里只有计划文件。提交之后，工作区里有意不提交的已修改文件剩下三个：`.cargo/config.toml` 和两个 `Cargo.lock`。

- [ ] **Step 5: 向使用者汇报**

汇报下面几项，不要省略：

- 两个仓库各自的分支名和提交数，说明都没有推送。
- `Cargo.lock` 有一处没有提交的变化，它来自 `.cargo/config.toml` 里的本地补丁。契约合入默认分支后，需要删掉补丁段并用 `git checkout -- Cargo.lock` 还原锁文件。
- 没有运行的验证，以及已知失败的测试。
- 历史消息接口仍然返回静音的消息（设计稿 5.4），以及生产环境没有续推次数上限（设计稿 5.3）。
- 执行过程中做出的每一项裁决：计划与实际不符时按什么处理、依据是什么、如果处理错了会有什么影响。
- 端到端用例里没有重新运行的用例（07、10、12），以及没有做的验证。
- 契约合入默认分支之后要做的事：合并契约仓的 `feat/continuation-input`，在本仓去掉 `.cargo/config.toml` 里的补丁段并还原两个锁文件，再更新 `Cargo.lock` 对契约的锁定，然后重新运行测试。
