# Workflow 合同校验 Implementation Plan

> **状态（2026-12-17）**：合同 15、发现 9、运行状态 10、受理 4、进度/控制/续跑 8、Boa 执行 7、工具 12、运行器 4、视图 6、准入 5、结构化返回 8、阶段事件 4、嵌套执行 5、嵌套文件型 4、服务门面 5、HTTP 9、续跑 6、门控 6、任务登记 6、子代理派发 3、布局 3——二十一个套件共 138 个用例全部通过；同一命令下插件生命周期套件 16 个用例通过。
>
> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 交付 Workflow 脚本的静态合同校验器（纯函数 + 稳定错误码 + 修复清单），作为 Workflow 子系统的第一块可测代码。

**Architecture:** 新模块挂在 `execution-plans` crate 下，与 `goal` 并列（`#[path = "../../workflow/src/mod.rs"]`）；校验器只依赖 `std`，不执行脚本、不派生代理；诊断模型携带错误码、说明、修复建议与最小正例；测试走 crate 级集成测试入口 `tests/workflow_contract.rs`。

**Tech Stack:** Rust 2024、无外部依赖、`#![warn(missing_docs)]` / `#![forbid(unsafe_code)]` 已由 crate 根声明。

**Spec:** `docs/superpowers/specs/2026-12-17-workflow-design-overview.md`（§3.2、§4.7、§B12）

## Global Constraints

- 对外暴露面零改动：本计划不新增工具、路由、事件或 DTO。
- 测试只放 `tests/`（与 `src/` 同级），`src/` 内禁止测试文件与内联用例；本计划用 `tests/workflow_contract.rs`。
- 所有公开项必须有文档注释；错误文案只含稳定错误码与固定说明，不回显脚本内容、提示词或路径。
- 提交由工作树验收流程统一处理，不在计划内自动 commit。
- 校验器不得执行脚本，也不得依赖其他插件；本切片不触碰 `workflow-contracts` 与 Cordis 服务槽。

## Review Focus

- 字符串/注释里出现 `import`、`Date.now`、`workflow(` 等字样时不得误报（用 1:1 掩码后的代码视图判断）。
- `meta` 前允许空行、`//` 与 `/* */` 注释；`export const meta` 与 `const meta` 都接受。
- `meta.phases` 允许 `[{ title: '...' }]` 与多元素；`name`/`description` 允许单双引号与反引号。
- 极短脚本（几个字符）与超长脚本（10 万字符）都要有线性行为，不 panic。
- 反模式计数只按代码视图里的 `agent(` 出现次数，不把 `agentType`、`agent_id` 算进去。

---

### Task 1: 模块骨架与诊断类型

**Files:**
- Create: `crates/core/plugins/execution-and-scheduling/workflow/src/mod.rs`
- Create: `crates/core/plugins/execution-and-scheduling/workflow/src/contract.rs`
- Modify: `crates/core/plugins/execution-and-scheduling/execution-plans/src/lib.rs`
- Test: `crates/core/plugins/execution-and-scheduling/execution-plans/tests/workflow_contract.rs`

**Interfaces:**
- Consumes: 无（新模块）。
- Produces: `codeagent_plugin_execution_plans::workflow::contract::{Diagnostic, Meta, validate}`、错误码常量 `EMPTY_SCRIPT` 等；`Diagnostic { code: &'static str, message: &'static str, fix: &'static str, example: &'static str }`。

- [ ] **Step 1: 写失败测试**

```rust
use codeagent_plugin_execution_plans::workflow::contract::{validate, EMPTY_SCRIPT};

#[test]
fn empty_script_is_rejected() {
    let diagnostics = validate("   \n\t\n").expect_err("empty script must be rejected");
    assert_eq!(diagnostics[0].code, EMPTY_SCRIPT);
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p codeagent-plugin-execution-plans --test workflow_contract`
Expected: 编译失败（模块不存在）。

- [ ] **Step 3: 建模块与类型**

`workflow/src/mod.rs` 声明 `pub mod contract;` 并写模块文档；`contract.rs` 定义 `Diagnostic`、`Meta`（`name`/`description`/`phases: Vec<String>`）、`validate` 骨架（空脚本 → `EMPTY_SCRIPT`）；`execution-plans/src/lib.rs` 加 `#[path = "../../workflow/src/mod.rs"] pub mod workflow;`。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p codeagent-plugin-execution-plans --test workflow_contract`
Expected: PASS。

### Task 2: meta 解析与必需字段

**Files:**
- Modify: `crates/core/plugins/execution-and-scheduling/workflow/src/contract.rs`
- Test: `crates/core/plugins/execution-and-scheduling/execution-plans/tests/workflow_contract.rs`

**Interfaces:**
- Consumes: Task 1 的 `validate`/`Diagnostic`。
- Produces: `validate` 成功时返回 `Meta`；错误码 `META_MISSING`、`META_NOT_FIRST`、`META_FIELD`。

- [ ] **Step 1: 写失败测试**

```rust
#[test]
fn meta_is_parsed() {
    let source = "export const meta = { name: 'refactor', description: '并行审查', phases: [{ title: '审查' }, { title: '修复' }] }\nreturn 1";
    let meta = validate(source).expect("valid script");
    assert_eq!(meta.name, "refactor");
    assert_eq!(meta.description, "并行审查");
    assert_eq!(meta.phases, ["审查", "修复"]);
}

#[test]
fn meta_must_come_first() {
    let diagnostics = validate("const x = 1\nexport const meta = { name: 'a', description: 'b', phases: [{ title: 'c' }] }")
        .expect_err("meta not first");
    assert!(diagnostics.iter().any(|d| d.code == META_NOT_FIRST));
}

#[test]
fn missing_description_is_reported() {
    let diagnostics = validate("export const meta = { name: 'a', phases: [{ title: 'c' }] }")
        .expect_err("missing description");
    assert!(diagnostics.iter().any(|d| d.code == META_FIELD));
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p codeagent-plugin-execution-plans --test workflow_contract`
Expected: 编译失败或断言失败（`META_NOT_FIRST`/`META_FIELD` 未定义）。

- [ ] **Step 3: 实现 meta 定位与字面量解析**

扫描代码视图跳过空白与注释，接受 `export const meta = {` 或 `const meta = {`；从 `{` 起取配对花括号原文；用小型扫描器取 `name`/`description` 字符串（`'`/`"`/`` ` ``）与 `phases` 数组里的 `title` 字符串；缺失字段逐个报 `META_FIELD`（message 指明缺哪个，不回显内容）。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p codeagent-plugin-execution-plans --test workflow_contract`
Expected: PASS。

### Task 3: 禁用能力、非确定性、TS/导出/围栏/反模式

**Files:**
- Modify: `crates/core/plugins/execution-and-scheduling/workflow/src/contract.rs`
- Test: `crates/core/plugins/execution-and-scheduling/execution-plans/tests/workflow_contract.rs`

**Interfaces:**
- Consumes: Task 2 的 `validate`。
- Produces: 错误码 `MARKDOWN_FENCE`、`CAPABILITY`、`NONDETERMINISTIC`、`TYPESCRIPT`、`EXPORT`、`LEGACY_WRAPPER`、`SERIAL_MEGA`。

- [ ] **Step 1: 写失败测试（每条规则一个用例）**

```rust
#[test]
fn forbidden_capabilities_are_rejected() {
    for source in ["import fs from 'fs'\nreturn 1", "const p = process.env.X\nreturn p", "const f = globalThis\nreturn f"] {
        let diagnostics = validate(source).expect_err("capability must be rejected");
        assert!(diagnostics.iter().any(|d| d.code == CAPABILITY), "{source}");
    }
}

#[test]
fn non_determinism_is_rejected() {
    for source in ["const t = Date.now()\nreturn t", "const r = Math.random()\nreturn r", "const d = new Date()\nreturn d"] {
        let diagnostics = validate(source).expect_err("non-determinism must be rejected");
        assert!(diagnostics.iter().any(|d| d.code == NONDETERMINISTIC), "{source}");
    }
}

#[test]
fn markdown_fence_is_rejected() {
    let diagnostics = validate("```js\nreturn 1\n```").expect_err("fence");
    assert!(diagnostics.iter().any(|d| d.code == MARKDOWN_FENCE));
}

#[test]
fn serial_mega_antipattern_is_rejected() {
    let mut script = String::from("export const meta = { name: 'a', description: 'b', phases: [{ title: 'c' }] }\n");
    for index in 0..6 {
        script.push_str(&format!("await agent('task {index}')\n"));
    }
    script.push_str("return 1");
    let diagnostics = validate(&script).expect_err("serial mega");
    assert!(diagnostics.iter().any(|d| d.code == SERIAL_MEGA));
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p codeagent-plugin-execution-plans --test workflow_contract`
Expected: 断言失败（规则未实现）。

- [ ] **Step 3: 实现规则**

先做 1:1 代码视图（字符串内容与注释替换为空格，保留字节长度），在代码视图上匹配：`import `、`require(`、`process.`、`fs.`、`globalThis`、`yield `；`Date.now`、`Math.random`、`new Date(`；`interface `、`enum `、`namespace `、`satisfies `、` as `、`import type`；出现第二个 `export ` 或 `export default`；裸 `workflow(`；围栏 ```` ``` ````；`agent(` 计数 ≥ 6 且无 `parallel(`/`sequential(`/`pipeline(`。每条规则只产出一条诊断，含错误码、固定说明、修复建议与最小正例。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p codeagent-plugin-execution-plans --test workflow_contract`
Expected: PASS。

### Task 4: 汇总入口与回归

**Files:**
- Modify: `crates/core/plugins/execution-and-scheduling/workflow/src/contract.rs`
- Test: `crates/core/plugins/execution-and-scheduling/execution-plans/tests/workflow_contract.rs`

- [ ] **Step 1: 写回归测试**

```rust
#[test]
fn valid_script_passes_with_all_rules() {
    let source = "export const meta = { name: 'refactor', description: '并行审查', phases: [{ title: '审查' }] }\nconst files = await agent('list files')\nreturn { files }";
    assert!(validate(source).is_ok());
}

#[test]
fn strings_and_comments_do_not_trigger_rules() {
    let source = "// import fs\n/* Date.now() */\nexport const meta = { name: 'a', description: 'import fs', phases: [{ title: 'c' }] }\nreturn 'Math.random'";
    assert!(validate(source).is_ok());
}

#[test]
fn diagnostics_are_stable_and_ordered() {
    let source = "```\nimport fs from 'fs'\n```";
    let diagnostics = validate(source).expect_err("multiple errors");
    let codes: Vec<_> = diagnostics.iter().map(|d| d.code).collect();
    assert_eq!(codes, [MARKDOWN_FENCE, CAPABILITY]);
}
```

- [ ] **Step 2: 跑测试确认通过**

Run: `cargo test -p codeagent-plugin-execution-plans --test workflow_contract`
Expected: PASS。

- [ ] **Step 3: 格式化与全 crate 检查**

Run: `rustfmt --edition 2024 --check`（对本次改动的 `.rs` 文件）
Run: `cargo test -p codeagent-plugin-execution-plans`
Expected: 全绿。

---

## 实现决策（2026-12-17）

| 决策 | 选择 | 说明 |
| --- | --- | --- |
| 契约位置 | 本仓 `crates/core/contracts/workflow-contracts` | 按"在本仓就行"落地；先放共享词汇（来源档位、发现根、发现结果），运行器端口与 Service 槽在受理/执行里程碑按需加入 |
| JS 引擎 | Boa（`boa_engine`） | 按"选 boa"落地；纯 Rust、无外部运行时；在"执行"里程碑引入依赖，不在本计划范围内 |

## M2 已落地（契约 + 发现）

- `workflow-contracts` crate：`WorkflowSource`（7 档，声明顺序即覆盖优先级）、`DiscoveryRoot`、`WorkflowScript`，带 `serde` 序列化。
- `workflow/src/discovery.rs`：`discover(&[DiscoveryRoot]) -> Vec<WorkflowScript>`，按调用方给出的低→高顺序扫描，同档内按文件名排序，同名高优先级覆盖；只接受 `.js`、≤1 MiB、名称合法且通过静态合同校验的脚本；目录缺失视为无该来源。
- `tests/workflow_discovery.rs`：9 个集成用例（覆盖、排序、过滤、跳过、名称规则、来源携带）。

## M3 已落地（运行状态机 + 归档 + 快照）

- `workflow/src/run.rs`：`RunStatus`（running/completed/failed/stopped）、`AgentStatus`（queued/running/completed/failed/skipped）、`RunState`/`AgentState` 与全部迁移；非法迁移返回 `TransitionError`；失败可重试回到 queued 并累加 attempts；跳过不改运行状态。
- `workflow/src/journal.rs`：7 类追加写事件（run_started / agent_queued / agent_started / agent_completed / agent_failed / agent_skipped / run_finished），一行一条 JSON，`read` 可回读。
- `workflow/src/snapshot.rs`：运行快照整文件覆写（临时文件 + 改名）、终态输出一次写入并覆写；两者都不留 `.tmp`。
- `tests/workflow_run.rs`：10 个集成用例（生命周期、重试、非法迁移、单次收敛、中止、跳过、归档回读、快照回读/覆写、输出覆写、无残留临时文件）。

## M4 已落地（受理编排与端口）

- `workflow/src/acceptance.rs`：`accept(...)` 固定顺序——脚本快照先行（不合规也落）→ 静态校验 → 任务登记 → 运行快照 + 归档 → 运行开始事件；登记失败只保留脚本快照。任务登记与事件走端口（`TaskRegistrar` / `RunEventSink`）。
- `workflow/src/run.rs`：`RunState.task_id`（`serde(default)`）。
- `tests/workflow_acceptance.rs`：4 个集成用例（全链路、非法脚本、登记失败、产物路径）。

## M5 已落地（阶段/进度、控制、续跑前缀）

- `workflow/src/run.rs`：`PhaseState` 与 `RunState.phases`（`serde(default)`）；`enter_phase` / `complete_phase` 校验顺序。
- `workflow/src/acceptance.rs`：受理时用 `meta.phases` 初始化阶段。
- `workflow/src/progress.rs`：`entries(state, recent_agents)` 聚合阶段与代理（默认只留最近 N 个代理）。
- `workflow/src/control.rs`：中止/跳过/重试的状态校验、归档事件与"是否重新派发"标记。
- `workflow/src/resume.rs`：`AgentFingerprint` 与 `reusable_prefix`，按"提示词 + 选项 + 入参"匹配，首个不一致即关闭前缀。
- `tests/workflow_progress.rs`：8 个集成用例（阶段顺序、代理裁剪、非法阶段迁移、跳过、重试、中止、前缀匹配、入参不一致）。

## M6 已落地（Boa 执行沙箱）

- `execution-plans/Cargo.toml`：引入 `boa_engine = "0.22"`（按"选 boa"的决定）。
- `workflow/src/execute.rs`：脚本包进 async 函数执行（支持顶层 `await`），提供 `agent`/`parallel`/`sequential`/`pipeline`/`phase`/`log`；`agent` 返回 Promise，宿主在独立线程调用 `AgentDispatcher`，主线程驱动 Boa 事件循环结算 Promise；`parallel`/`pipeline` 单分支失败转 `null`，`sequential` 同语义；`phase` 进入/恢复、`log` 记录；`subWorkflow` 暂未实现。
- `tests/workflow_execute.rs`：7 个集成用例（返回值、代理结果、并发派发、顺序、日志、错误捕获、失败转 null）。

## M7 已落地（端到端运行器）

- `workflow/src/runner.rs`：`run(input, registrar, sink, dispatcher)` 串起受理 → 执行 → 代理终态入快照/归档 → 终态输出；执行失败也写失败产物并返回 `RunError::Execution`。
- `workflow/src/acceptance.rs`：`AcceptedRun` 增加 `output` 路径；`AcceptanceInput` 改为 `Copy`，供运行器复用入参。
- `tests/workflow_runner.rs`：4 个集成用例（成功全链路、执行失败、受理拒绝不执行、代理失败明细）。

## M8 已落地（查询视图）

- `workflow-contracts`：新增 `ScriptMeta`；`WorkflowScript` 携带解析后的 `meta`。
- `workflow/src/discovery.rs`：发现时保存 `meta`，供模板列表使用。
- `workflow/src/snapshot.rs`：`RunOutput` 增加 `logs`（`serde(default)`）。
- `workflow/src/runner.rs`：把执行期日志写进终态输出。
- `workflow/src/views.rs`：`templates`、`list_runs`、`detail` 三个只读视图；列表按受理时刻倒序、跳过无快照目录，详情读快照 + 输出 + 归档。
- `tests/workflow_views.rs`：6 个集成用例（模板元信息、缺失目录、跳过坏目录、列表/详情、倒序、缺失运行）。

## M9 已落地（准入队列与配额）

- `workflow/src/admission.rs`：`Quota`（默认 1000 代理 / 并发 10，并发下限 1）、`Admission`（`register` 同步判总数、`acquire` 阻塞等并发位、`Permit` 析构归还）、`AgentLimit`。
- `workflow/src/execute.rs`：`execute_with_quota(source, dispatcher, quota)`；`agent()` 先 `register`（超限同步抛错），worker 线程 `acquire` 并发位后再派发，主线程不被阻塞。
- `tests/workflow_admission.rs`：5 个集成用例（默认配额、总数上限、并发等待与归还、执行器并发封顶、超总额拒绝）。

## M10 已落地（结构化返回）

- `workflow/src/schema.rs`：最小 JSON Schema 子集校验（`type`/`required`/`properties`/`items`/`enum`），错误带路径。
- `workflow/src/execute.rs`：`agent(prompt, { schema })` 先校验 schema 是对象（否则同步抛错、不派发）；派发结果在 worker 线程序列化前校验，不合规以 Promise 拒绝（`parallel`/`pipeline` 转为 `null`）。
- `tests/workflow_schema.rs`：8 个集成用例（必填/类型/嵌套数组/enum/非对象 schema、执行器通过、违约拒绝、非法 schema 不派发、parallel 转 null、违约记录为代理失败）。

## M11 已落地（阶段/日志事件 + 嵌套子运行）

- `workflow/src/journal.rs`：新增 `log` / `phase_entered` / `phase_completed` 三类归档事件。
- `workflow/src/execute.rs`：
  - `PhaseEvent`（进入/完成）随执行结果返回；`phase()`/`__phaseRestore` 记录阶段变化。
  - `ExecutionConfig`（quota / depth / 嵌套端口）、`SubWorkflowRunner` 端口、`subWorkflow(path, args)` 原语；主运行 depth 0，子运行 depth 1，超过一层或未配置端口时同步报错（不派发）。
- `workflow/src/runner.rs`：日志与阶段事件写入归档，并把阶段推进应用到运行状态。
- `tests/workflow_phases.rs`：4 个用例（归档事件、状态推进、仅进入、日志落输出）。
- `tests/workflow_subworkflow.rs`：5 个用例（结果回传、未配置拒绝、超层拒绝、子运行失败、对象形式入参）。

## M12 已落地（服务门面）

- `workflow/src/service.rs`：`WorkflowService` 持有产物目录、发现根与四个端口（任务登记、运行事件、子代理派发、嵌套子运行）；提供 `templates` / `runs` / `detail` / `run_named` / `run_source` / `abort` / `skip` / `retry`；控制动作读快照、走状态机、写回快照与归档。
- `workflow/src/runner.rs`：新增 `run_with_config`，把配额、深度与嵌套端口传进执行层。
- `tests/workflow_service.rs`：5 个集成用例（模板/运行查询、缺失名称、跳过运行中代理、重试失败代理、已完成运行拒绝中止）。

## M13 已落地（`Workflow` 工具）

- `workflow/src/tool.rs`：`Workflow` 工具定义（`script` / `scriptPath` / `name` / `args`，`additionalProperties: false`），优先级 `scriptPath` > `script` > `name`；同步跑完一次运行并返回 `{runId,name,status,result,agents}`；错误码 `workflow_invalid_input` / `workflow_not_found` / `workflow_rejected` / `workflow_control` / `workflow_failed`。
- `workflow/src/acceptance.rs`：`TaskRegistrar` / `RunEventSink` 增加 `Send + Sync` 约束（工具异步体需要）。
- `tests/workflow_tool.rs`：7 个集成用例（工具名、内联脚本、缺失名称、脚本路径、未知字段、缺来源、`scriptPath` 优先）。

## M14 已落地（7 条 REST 路由）

- `workflow/src/service.rs`：`WorkflowService` 可克隆；`run_source_with_id` 与 `start_named`（后台线程跑完受理+执行，立即返回运行标识）。
- `workflow/src/http.rs`：`router(Arc<WorkflowService>)` 提供 `GET /workflow/templates`、`GET /workflow/list`、`POST /workflow/{workflowName}/run`（返回 `status:"running"`）、`GET /workflow/{runId}`、`POST /workflow/{runId}/abort`、`POST /workflow/{runId}/agents/{agentId}/skip`、`POST /workflow/{runId}/agents/{agentId}/retry`；错误映射 404/409/500。
- `tests/workflow_http.rs`：4 个集成用例（模板/列表形状、运行→详情到终态、终态控制 409、缺失运行 404）。

## M15 已落地（续跑接线）

- `workflow/src/execute.rs`：只读入参 `args`（`__argsJson` 全局）；`ExecutionConfig` 增加 `args_json` 与 `reuse`；`agent()` 先比对复用前缀（提示词 + 选项 + 入参），命中则不发派并标记 `reused`，首次不一致即关闭前缀；`AgentRecord` 携带选项、结果与复用标记。
- `workflow/src/journal.rs`：新增 `agent_succeeded` 事件（提示词、选项、入参、结果、是否复用）。
- `workflow/src/resume.rs`：`reusable_from_journal` 从归档收集成功结果。
- `workflow/src/service.rs`：`resume(previous_run_id, now_ms)` 读上轮脚本快照与归档、复用成功前缀、以入参一致为前提重跑；源运行仍在进行时拒绝。
- `tests/workflow_resume.rs`：6 个集成用例（命中复用、失配派发、前缀部分复用、入参不一致、服务续跑不重派、运行中拒绝续跑）。

## M16 已落地（放行门控）

- `workflow/src/gate.rs`：`ScriptIdentity`（路径 + 内容哈希）、`ScriptRule`（两者同时匹配才免询问）、`ApprovalPort` 端口、`decide(named, rules, identity, approval)`（命名/命中规则直接放行；无审批端口时拒绝，不默认放行）、`unchanged`（审查后重读比对）。
- `tests/workflow_gate.rs`：6 个集成用例（命名、规则绑定路径与哈希、规则命中、无端口拒绝、审批三种结果、审查后替换检测）。

## M17 已落地（HTTP 契约对齐）

- `workflow/src/http.rs`：`POST /workflow/{workflowName}/run` 改为解析冻结契约的请求体（`session_id` 必填非空、`args` / `directory` 可选、未声明字段拒绝）；响应**只有** `workflowName` / `status` / `input` / `session_id` 四个字段，不再额外返回 `runId`（运行标识从列表取得）；空会话 400，缺字段按反序列化拒绝。
- `tests/workflow_http.rs`：新增空会话用例，运行用例改为按契约取运行标识并断言响应恰四字段（5 个用例）。

## M18 已落地（HTTP 响应类型化）

- `workflow/src/http.rs`：`run` / `abort` / `skip` / `retry` 四个响应改用 `core-wire::responses::workflow` 的冻结 DTO（`WorkflowRunResponse`、`WorkflowAbortResponse`、`WorkflowSkipAgentResponse`、`WorkflowRetryAgentResponse`），字段与序列化由类型保证；`layout` 与 `detail` 仍用内部视图装配（完整 `WorkflowRunDetail` / `WorkflowRunArtifact` 对齐留待下一步）。
- `tests/workflow_http.rs`：5 个用例保持不变并全部通过（类型化后序列化形状未变）。

## M19 已落地（列表/详情契约类型化）

- `workflow/src/views.rs`：`RunSummary` / `RunDetail` 增加 `task_id`、`started_at_ms`、`ended_at_ms`。
- `workflow/src/http.rs`：
  - `templates` → `WorkflowTemplatesResponse { workflows }`（契约字段名是 `workflows`，此前误写 `templates`）。
  - `list` → `WorkflowRunsListResponse`，每项 `WorkflowRunArtifact` 补齐 `scriptPath` / `journalPath` / `transcriptSubdir` / 令牌与耗时 / `startTime` / `endTime` / `timestamp`。
  - `detail` → `WorkflowRunDetail`（`WorkflowPhase`、`workflowProgress`、`budget` 等可选字段按契约补空），路径与耗时由产物目录推导。
  - 新增 `format_timestamp`：Unix 毫秒 → UTC RFC 3339 秒级字符串（Howard Hinnant 日期算法）。
- `tests/workflow_http.rs`：新增时间戳用例，模板字段改为 `workflows`，列表/详情断言路径、时间戳与 `agentCount`（6 个用例）。

## M20 已落地（进度数据填充）

- `workflow/src/views.rs`：`RunDetail` 增加 `progress: Vec<ProgressEntry>`，由 `progress::entries(&state, 0)` 聚合（阶段 + 全部代理）。
- `workflow/src/http.rs`：`workflowProgress` 从空数组改为逐条序列化（`kind=phase` 带 `title`/`completed`，`kind=agent` 带 `agentId`/`label`/`status`/`attempts`/`error`）。
- `tests/workflow_views.rs` / `tests/workflow_http.rs`：断言阶段与代理条目出现。

## M21 已落地（工具后台化）

- `workflow/src/tool.rs`：`name` 来源改为后台启动（`start_named`），工具立即返回 `{runId,name,status:"running",agents:0}` 回执；`script` / `scriptPath` 仍同步执行并返回终态（内联脚本需要在返回前完成合同校验与拒绝）。
- 输出描述新增 `running → "workflow started"`。
- `tests/workflow_tool.rs`：新增"启动回执 + 轮询到完成"用例（8 个用例）。

## M22 已落地（文件型嵌套子运行）

- `workflow/src/nested.rs`：`FileSubWorkflowRunner`——把 `subWorkflow(path)` 解析到发现根（绝对路径或相对某个根，拒绝隐式 CWD 查找），校验合同后以 depth=1 执行，入参经 `args` 注入，子运行内再嵌套被拒绝。
- `workflow/src/service.rs`：`WorkflowService::new` 在调用方未提供嵌套端口时自动装配文件型端口，命名工作流与内联脚本都可直接 `subWorkflow`。
- `tests/workflow_nested.rs`：4 个集成用例（同根执行、入参注入、一层限制、缺失脚本）。

## M23 已落地（`args` 真正注入）

- `workflow/src/service.rs`：新增 `run_named_with_args` / `run_source_with_args` / `start_named_with_args`；`run_source_with_id` 接收 `args_json` 并写进执行配置（原实现构造配置时忽略 `args`）。
- `workflow/src/tool.rs`：工具入参 `args` 序列化后传给服务（内联脚本与命名工作流都生效）。
- `workflow/src/http.rs`：`WorkflowRunBody.args` 传给后台启动（此前被忽略）。
- `tests/workflow_http.rs` / `tests/workflow_tool.rs`：各新增一个"脚本读取 `args.x`"用例。

## M24 已落地（任务注册表适配器，接线第一步）

- `execution-plans/Cargo.toml`：新增 `task-jobs-contracts` 依赖（工作区既有契约包）。
- `workflow/src/acceptance.rs`：`AcceptanceInput` 增加 `session_id`，`RegistrationRequest` 携带调用方会话；`RunEventSink` 增加默认空实现的 `run_finished`。
- `workflow/src/runner.rs`：终态输出后回调 `run_finished`（成功与失败都结算）。
- `workflow/src/task_registry.rs`：`TaskJobsRegistrar` 实现 `TaskRegistrar` + `RunEventSink`——用会话登记 `Managed` 任务（无会话拒绝）、运行标识到 `JobId` 的映射、结束时映射 `Completed/Failed` 并 `finish`。
- `tests/workflow_task_jobs.rs`：6 个集成用例（缺会话拒绝、登记形状与 owner、成功/失败结算、未知运行不结算、完整运行登记并结算）。

## M25 已落地（子代理派发适配器，接线第二步）

- `execution-plans/Cargo.toml`：新增 `subagent-contracts` 依赖（工作区契约包）。
- `workflow/src/subagent_dispatch.rs`：`SubagentDispatcher` 实现 `AgentDispatcher`——把 `agent(prompt, options)` 的选项映射到 `DispatchInput`（`subagentType` / `isolation`（`worktree` / `fork`）/ `model` / `permissionMode` / `cwd` / `maxTurns`），用构造时钉住的会话与代理标识构造 `CallerContext`，经运行时句柄同步等待 `Subagent::dispatch`；**只接受同步结果**，后台/继承/静默形态按失败处理。
- `tests/workflow_subagent_dispatch.rs`：3 个集成用例（选项映射与同步内容、非同步形态拒绝、空内容转 `null`）。

## M26 已落地（HTTP 会话贯通）

- `workflow/src/service.rs`：新增 `run_source_with_session` / `start_named_with_options` 与内部 `run_source_full`；HTTP 的 `session_id` 现在会随 `AcceptanceInput` 进入受理，交给 `TaskJobsRegistrar` 登记任务。
- `workflow/src/http.rs`：`run` 调用 `start_named_with_options(..., Some(&body.session_id), ...)`。
- `tests/workflow_http.rs`：注册端口改为记录会话；新增"session_id 到达任务登记"用例（8 个用例）。

## M27 已落地（插件装配 + 每次运行的调用方）

- `workflow/src/execute.rs`：新增 `CallerIdentity`；`AgentRequest` 与 `ExecutionConfig` 携带 caller，执行器在每次 `agent()` 派发时附上。
- `workflow/src/subagent_dispatch.rs`：`SubagentDispatcher` 改为只持有端口与运行时句柄，`CallerContext` 从 `AgentRequest.caller` 取——同一插件进程里的不同运行不再共享一个"父身份"。
- `workflow/src/service.rs`：`run_*_with_caller` / `start_named_with_options(caller)`；`scriptPath` 白名单（只允许 `<runs_root>/scripts` 与 `<storage>/subagents/workflows`）。
- `workflow/src/layout.rs`：`WorkspaceLayout` 从配置根与项目根推导用户/项目脚本根、净化后的项目产物根与 `workflows/` 运行根。
- `workflow/src/tool.rs`：工具从 `ToolExecution` 的可信调用方取会话与 agent；`scriptPath` 越界在派发前拒绝。
- `workflow/src/http.rs`：HTTP 入口以 `session_id` 同时作为会话与父身份（与参考实现的 `agentId ?? sessionId` 一致）；新增 `register`，把 7 条路由登记到宿主 HTTP 服务。
- `execution-plans/src/plugin.rs`：`WorkflowAssembly` 配置 + `mount_workflow`：任务槽与子代理槽在位时构造 `WorkflowService`、注册 `Workflow` 工具与 7 条路由，代次退出时撤回工具；任一端口缺席时只记 WARN 并跳过。
- `bootstrap-runtime`：挂载 execution-plans 时传入 `config_home`（与 session 配置一致）与当前项目根；插件测试显式传 `workflow: None`。
- 黑盒测试：`workflow_http` 断言"HTTP 的 session 会变成子代理派发的 caller"；`workflow_tool` 断言"工具入口的 caller 会到达派发"；`workflow_layout` 覆盖目录净化与发现根顺序；`plugin` 套件在 `workflow: None` 下保持通过。

## M28 已落地（能力目录划分 + 测试随源码 + 自装配）

- **目录按原子能力划分**：`contract/`（合同校验）、`execution/`（Boa 沙箱、配额、Schema、嵌套）、`runs/`（状态/归档/快照/受理/进度/控制/续跑）、`api/`（服务门面、工具、REST、视图）、`adapters/`（任务槽、子代理槽）；`discovery` / `layout` / `gate` / `plugin` 留在根。
- **测试随源码**：21 个集成测试从 `execution-plans/tests/` 移到 `workflow/tests/`，由 execution-plans 的 `[[test]]` 显式指向（Cargo 要求测试目标属于某个包）。测试布局门禁通过。
- **自装配（照 goal 的模块形式）**：装配逻辑从 execution-plans 的 `plugin.rs` 移到 `workflow/src/plugin.rs` 的 `mount`/`WorkflowConfig`；execution-plans 只在 apply 里调用一次，失败映射成插件装配错误。`Workflow` 工具与 7 条路由的注册、代次退出撤回都在 workflow 模块内。

## M29 已落地（P0-1：结构化返回 + 子代理可见性）

- `adapters/subagent_dispatch.rs`：请求带 `schema` 时，把子代理交回的 JSON 文本解析成对象；非 JSON、空内容按派发失败返回，失败文案稳定，再由执行器的 schema 校验决定形状。
- `api/tool.rs`：`workflow_tool_visible` / `without_workflow_tool` / `visibility_listener` / `mount_visibility`；在 `pre/context` 里对 `query_source=subagent` 的会话删掉 `Workflow` 工具。
- `plugin.rs`：`mount` 登记可见性监听器；登记失败按 `Visibility` 装配错误处理。
- 测试：子代理派发 3→6（结构化解析、非 JSON、空内容），工具 11→12（子代理会话不可见）。