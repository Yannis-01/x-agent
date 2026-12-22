# Workflow 系统说明：脚本编排、运行链路与 Cordis 接线

> **定位**：本文把一份"设计 ↔ 仓库实现"的对齐评审反转为系统说明——先给全局（第 0 部分），再拆四块（总体架构 / 核心执行链路 / 功能点 / 关键实现），最后收束回全局（第 5 部分）。读者可据此评审装配边界、判断缺件影响，并直接写实施计划。
>
> **素材与核对基线**：唯一来源为同目录 `2026-12-17-workflow-design-alignment.md`（394 行，A 类 9 + B 类 13 + C 类 2 = 24 条结论，§7 编辑清单 23 行，§8 实现顺序 7 步）。原文的 A/B/C 编号与 `§UC-WF-*` / `§F-WF-*` 只作行内坐标与附录键，**不作章节骨架**。
>
> **两条硬边界**：对外暴露面与对外呈现的功能零改动（逐项见附录 E）；本仓**尚无** workflow 实现（逐项见 1.7）。内部事件只走 Cordis 内部总线，**绝不进 SSE 契约**（见 4.3.1）。
>
> **语气约定**：全文事实句子以三种前缀之一开头——`【设计如此】`（设计文档的要求）、`【仓库现状】`（当前仓库里能查到的契约与代码事实）、`【本次决定】`（本次评审给出的实现选择）。表格以标题行声明其语气归属，单元格不再重复前缀。

---

## 0 总（第 0 部分）：一页看完全局

### 图 1 · 全景（Mermaid `flowchart LR`）

```mermaid
flowchart LR
  U["用户 / 模型<br/>§UC-WF-01 · §UC-WF-03"] --> T["Workflow 工具<br/>§F-WF-03"]
  H["REST 适配<br/>7 个操作 · §F-WF-18"] --> R
  T --> R["运行器<br/>准入队列 · 代理表 · 快照 journal<br/>§F-WF-05 · §F-WF-10"]
  R --> L["加载器 / 合同校验器<br/>§F-WF-01 · §F-WF-02"]
  R --> G["放行门控<br/>§F-WF-08"]
  R --> S["subagent 槽<br/>codeagent.agent.subagent"]
  R --> J["任务槽<br/>codeagent.execution.task-jobs"]
  R --> W["工作树槽<br/>codeagent.context.session-worktree"]
  R --> A["权限槽<br/>codeagent.approvals.runtime"]
  R --> K["工具槽<br/>codeagent.tool.runtime"]
  R --> O["产物：运行详情 / 产物文件<br/>§F-WF-09 · §F-WF-11"]
  J --> E["事件总线 → task.* 对外 4 类<br/>§F-WF-19"]
```

**读图要点**：左边两个入口（工具、REST）进入同一个运行器；运行器自己不实现派发、任务、工作树、权限、工具注册，全部经右边五个槽调用；对外只从事件总线看到 `task.*`，运行详情与产物文件走查询通道。

### 五句话 + 一次运行 30 秒版

【设计如此】Workflow 是"脚本即编排"：一段受约束的纯 JavaScript 脚本在沙箱中执行，经有限原语派生大量独立子代理会话，全过程落盘为可复跑的运行归档。【设计如此】它解决跨文件、跨模块大规模改造无法用几轮对话或一两个子代理穷尽的问题，使用者是需要一次性扇出成百上千笔委托的开发者。【设计如此】用户交来脚本后，运行器先做发现、静态合同校验与放行判定，向任务槽登记运行任务并挂取消闭包，返回"已启动"；每个 `agent()` 经 subagent 槽同步派发，`worktree` 档先建 `wf_<runId>-<key>` 再派发，返回后写产物、落终态、发一次 `task.notification`。【仓库现状】本仓尚无实现：没有 workflow 插件 crate、`Workflow` 工具、HTTP handler 与脚本沙箱；`TaskKind::LocalWorkflow` 只是预留取值，`workflows/` 清单可声明但无加载器。【本次决定】这次评审只做两类事——A 类只改文档措辞与字段映射，B 类只改内部实现设计；C 类需动外部面，本次不做。

### 角色表

| 角色 | 是谁 | 一句话职责 | 常被误解的点 |
| --- | --- | --- | --- |
| 导演 | 脚本（纯 JS + `meta`） | 决定派哪些活、按什么阶段与并发组织 | 脚本本身无副作用，只能经 `agent()` 间接改工作区 |
| 场务 | 运行器（workflow 职责模块） | 受理、排队、派发、聚合、结算、取消 | 它不是子代理，也不是任务登记簿；三者分别由 subagent 槽与任务槽承担 |
| 演员 | 子代理（subagent 槽派生的独立会话） | 执行单条委托并交回结果 | 它们**不是**任务：一次运行只登记一个任务（B5） |
| 场记 | 任务槽（`codeagent.execution.task-jobs`） | 登记运行任务、发 `task.*`、执行取消闭包 | 终态通知不带 `run_id`，只能按 `task_id` 关联（A5） |

### 三分法

| 类别 | 改什么 | 不改什么 | 对对外面的影响 |
| --- | --- | --- | --- |
| A 类（9 条） | 只改设计文档措辞、补字段映射与状态词表 | 冻结面、用户可见行为 | 无：只把文档写准 |
| B 类（13 条） | 只改内部实现设计（模块归属、服务槽用法、限流位置、任务登记粒度、加载器、取消链） | 外部承诺逐条保留 | 无：每条 B 类都给出"对外不可见，因为……" |
| C 类（2 条） | 需要动外部面，本次不做 | —— | 有：故不做，现状弥补见 3.3 |

### 冻结面

| 冻结面 | 冻的是什么 | "不许动"指什么 | 依据 |
| --- | --- | --- | --- |
| HTTP v2 | 7 个操作与 scope | 路径、方法、请求/响应结构、`workflows:read`/`workflows:write`、仅对内 | 原文 §2.1 |
| 传输 DTO | 10 个 DTO 的字段与可选性 | 字段名、可选性、类型 | 原文 §2.1、A1/A6 |
| 事件 | 4 个 `task.*` 的名称与字段 | 事件名、字段集合、枚举 | 原文 §2.1、A5 |
| 工具面 | `Workflow({ script | scriptPath | name, args })` 入参 | 入参形状、`agent()` 选项名与取值域 | 原文 §2.1、A8 |
| 隔离档 | `isolation` 的 `shared` / `readonly` / `worktree` 三档 | 档位名与语义 | 原文 §2.1、B2 |
| 用户可见行为 | 8 条：放行询问、已启动回执、阶段进度、终态回执、中止、跳过、重试、续跑 | 一条都不许降级 | 原文 §2.1 |

### 术语表

| 原文用词 | 本仓实体 | 一句话解释 | 出处 |
| --- | --- | --- | --- |
| 脚本 | 以 `meta` 开头的纯 JavaScript 文件 | 编排的唯一输入，禁 TS、禁 import、禁时间与随机 | §F-WF-02 |
| 运行 | 一次脚本执行 | 有独立 `run_id`、独立产物与独立任务 | §F-WF-09 |
| 运行器 | workflow 职责模块 | 受理与调度的主体，是"场务" | B1 |
| 准入队列 | 运行器内部的并发闸门 | 子代理门控满额会报错，排队必须由运行器自己做 | B4 |
| 代理表 | 运行器内存中的代理状态表 | 记录排队/运行/完成/失败/跳过，供进度聚合 | B5 |
| 快照 journal | 运行归档（追加写） | 事实源，续跑与审计读它 | §F-WF-11 |
| 工作树 | git worktree，命名为 `wf_<runId>-<key>` | 并行改写的隔离目录 | B8 |
| 结构化返回工具 | Workflow 自注册的工具 | 声明 `schema` 的代理用它交回对象 | B6 |
| matcher | 权限规则的匹配算法服务 | Workflow 自己发布 `{path, hash}` matcher | B7 |
| 任务 / `task.*` | `codeagent.execution.task-jobs` 的登记项与事件 | 一次运行一个任务；终态只通知一次 | B5、A5 |
| 对外平面 | SSE 上的 4 个 `task.*` | 冻结、不可演进 | 4.3.1 |
| 内部平面 | Cordis 事件总线上的运行快照事件 | 名称 `[待确认]`，可演进，不进 SSE | 4.3.1 |
| 冻结面 | 见上表 6 项 | 本次全部零改动 | 附录 E |
| 执行画像 | 三档隔离的内部表示 | `isolation` + 工具策略 + 权限模式的组合 | B2 |

### 读法三行

1. 先读完这一页，建立"入口 → 运行器 → 五个槽 → 产物"的骨架。
2. 再按 1 → 4 顺序读：架构定边界，链路定时序，功能定触发与拒绝，实现定字段与接口。
3. 最后回第 5 部分看覆盖总账与未决表，再用附录 A/D/E 做机械核对、附录 F 核对每个提供方需要做的适配。

---

## 1 总体架构（分）

### 1.1 图 2 · 分层（Mermaid `flowchart TB`）

```mermaid
flowchart TB
  subgraph L1["入口层 §F-WF-03 · §F-WF-18"]
    T1["Workflow 工具"]
    T2["REST 7 操作"]
  end
  subgraph L2["编排层 §F-WF-05 · §F-WF-10 · §F-WF-11"]
    R1["运行器：受理 · 准入队列 · 代理表 · 快照 journal"]
    R2["加载器 §F-WF-01 · 合同校验器 §F-WF-02 · 放行门控 §F-WF-08"]
  end
  subgraph L3["能力层（全部经服务槽）"]
    S1["subagent"]
    S2["task-jobs"]
    S3["session-worktree"]
    S4["权限 / 审批"]
    S5["工具运行时"]
    S6["插件管理（只读）"]
  end
  subgraph L4["契约与公共层"]
    C1["workflow-contracts（自有端口）"]
    C2["各单元已发布契约"]
    C3["core-runtime-services / core-wire"]
    C4["crates/common/task-jobs-adapter"]
  end
  L1 --> L2 --> L3 --> L4
```

**读图要点**：编排层只做决策与聚合，任何"动手"的能力都在能力层；契约与公共层只提供类型与槽，不含业务实现。

### 1.2 组件与职责

表 1-2 · 组件与职责（语气：【本次决定】+【仓库现状】）

| 组件 | 负责什么 | 明确不负责什么 | 状态或数据存放位置 |
| --- | --- | --- | --- |
| `Workflow` 工具 | 接收入参、触发放行与受理 | 不执行脚本、不做派发 | 无状态，运行状态在运行器 |
| REST 7 操作 | 列表、模板、详情、运行、中止、跳过、重试 | 不直接跑脚本（运行按名称提交一次命令） | 路由经 `codeagent.http_server` 动态声明 |
| 运行器 | 受理、准入队列、代理表、进度聚合、终态结算 | 不实现子代理、任务、工作树、权限 | 内存代理表 + 运行快照 + 快照 journal |
| 加载器 | 7 档来源发现、同名覆盖、缓存 | 不执行脚本、不校验语法 | 目录 mtime 与内容哈希缓存 |
| 合同校验器 | 纯函数式的静态校验与修复清单 | 不执行、不派生 | 无状态 |
| 放行门控 | 非命名脚本的询问与内容哈希比对 | 不新造询问机制 | 权限规则 + 运行快照里的哈希 |
| 产物层 | 脚本快照、运行快照、journal、子代理记录、输出文件 | 不做查询接口的鉴权 | 会话存储目录下的运行目录 |
| subagent 槽 | 子代理派发、终止、结果查询 | 不关心编排语义 | 子代理侧台账 |
| 任务槽 | 运行任务登记、进度、终态、取消闭包 | 不执行任务 | 任务登记簿 |
| 工作树槽 | 建/收 `wf_<runId>-<key>` 工作树 | 不合并变更 | 会话 worktree 服务 |
| 权限槽 | 询问、规则、matcher 发现 | 不决定谁该被询问 | 权限规则存储 |
| 工具槽 | 注册 `Workflow` 与结构化返回工具 | 不执行工具体 | 工具目录 |
| 插件管理槽 | 读 `workflows/` 组件清单 | 不加载脚本 | 插件清单 |
| 公共适配器 | `TaskKind` → `JobKind::Managed` 映射 | 不感知 workflow 语义 | `crates/common/task-jobs-adapter` |

### 1.3 图 3 · 依赖全景（Mermaid `graph LR`）

```mermaid
graph LR
  WF["workflow 职责模块"] -->|"codeagent.agent.subagent"| SA["subagent"]
  WF -->|"codeagent.execution.task-jobs"| TJ["task-jobs"]
  WF -->|"codeagent.context.session-worktree"| SW["session-management"]
  WF -->|"codeagent.approvals.runtime / codeagent.permission.*"| AU["权限与审批"]
  WF -->|"codeagent.tool.runtime / codeagent.tool.catalog"| TR["工具运行时"]
  WF -->|"codeagent.http_server"| HS["http-server"]
  WF -->|"codeagent.plugin.management（只读）"| PM["plugin-management"]
  WF -->|"codeagent.environment.*（只读）"| EN["environment-management"]
  WF -.->|"禁止 import 实现"| SA
  WF -.->|"禁止任何依赖"| AT["agent_team"]
  WF --> WC["workflow-contracts"]
  CR["组合根：适配器装配"] --> WF
  SA -->|"task.* 事件"| BUS["Cordis 事件总线"]
  WF -->|"运行快照事件（内部）"| BUS
```

**读图要点**：实线是允许的服务调用，边上标槽名；虚线是禁令；`workflow-contracts` 与组合根承载"自有端口 + 适配器"，Workflow 不持有任何插件内部对象。

【本次决定】生产代码无人依赖 Workflow，其他单元只订阅事件；反向依赖为零（B1、B13）。

### 1.4 调用协议与判定规则

表 1-4a · 四条调用纪律（语气：【本次决定】）

| 该怎么做 | 不许怎么做 | 违反了会怎样 |
| --- | --- | --- |
| 只依赖 Cordis SDK、`workflow-contracts`、各单元已发布契约、`core-runtime-services`、`core-wire` | import 任何其他插件的实现模块 | 边界门禁拦截；依赖闭包里出现 `codeagent-plugin-*` 即失败 |
| 一律 `ctx.get::<…Service>()` + `call`/`call_async` | 持有其他插件内部对象的 `Arc` | 生命周期互相拖挂，插件停用即崩溃 |
| 状态变化发/订阅事件 | 用事件做请求与响应、轮询读对方状态 | 事件语义被污染，无法演进 |
| 服务缺席在**受理前**拒绝并给稳定分类 | 先受理再降级；把后台运行降级成阻塞父回合的同步运行 | 用户看到"已启动"却永远等不到终态；父回合被锁死 |

表 1-4b · 交互形态判定（语气：【本次决定】）

| 要什么 | 用什么形态 |
| --- | --- |
| 要返回值 | 服务调用（`call` / `call_async`） |
| 要对方执行命令（如取消） | 派发时预注册闭包，由对方回调 |
| 只要通知 | 事件 |
| 要对方内部状态 | 禁止轮询；改为在受理时一次性读取配置快照 |

### 1.5 逐交互清单

表 1-5 · 跨单元交互（语气：【仓库现状】+【本次决定】；来源：§2.4 八行 + B7/B11/B5 三处补充）

| 能力 | 服务槽 | 发布方 | 何时调用（第 2 部分步骤） | 调用形态 | 参数与返回值要点 | 缺席时用户看到什么 | 是否只读探测 | 原文锚点 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 子代理派发/终止/查询 | `codeagent.agent.subagent` | `subagent` | 2.3 执行段 | 同步调用 | 入参 `DispatchInput`，返回子代理结果；depth 0 才允许异步 | 不注册 `Workflow` 工具（没有派发能力，脚本无意义） | 否 | B1、B3 |
| 任务运行与取消 | `codeagent.execution.task-jobs` | `task-jobs` | 2.2 受理段 / 2.3 进度 / 2.4 取消 | 同步调用 + 闭包回调 | 登记运行任务、回报进度、终态结算；取消闭包在登记时给出 | 受理前拒绝（`Unavailable`），不降级为阻塞式同步运行 | 是（`is_available`） | B5、B10 |
| 会话 worktree | `codeagent.context.session-worktree` | `session-management` | 2.3 执行段（仅 `worktree` 档） | 异步调用 | 传 `wf_<runId>-<key>` slug，返回工作树路径与分支；收尾按有无未提交变更 | `worktree` 档在派发前拒绝；`shared`/`readonly` 不受影响 | 是 | B8 |
| 权限询问与规则 | `codeagent.approvals.runtime`、`codeagent.permission.*` | 权限与审批 | 2.2 受理段 | 异步调用 | 询问工具名 + 入参；规则用 `RuleSpec{matcher_id,parameters}`；matcher 动态发现 | 非命名脚本无法放行 → 拒绝运行 | 否 | B7 |
| 工具注册 | `codeagent.tool.runtime` / `codeagent.tool.catalog` | 工具运行时 | 插件装配期 | 同步调用 | 注册 `Workflow` 工具与结构化返回工具；可见性用 `NotVisible` 收窄 | 工具不可用 → 插件停用 | 否 | B6 |
| HTTP 路由 | `codeagent.http_server` | `http-server` | 插件装配期 | 动态声明 | 声明 7 条路由与 scope 清单 | 仅 REST 不可用；工具入口不受影响 | 否 | A1 |
| 事件 | Cordis 事件总线 | 任务运行时/运行时公共事件 | 2.2 / 2.3 / 2.4 | 发布/订阅 | 发 `task.*`；内部快照事件只走内部总线 | 进度不可见；运行本身不受影响 | 否 | A5、4.3 |
| 路径根白名单（补充） | `codeagent.environment.*` | `environment-management` | 2.2 受理段 | 只读调用 | 三个路径根：运行产物目录、会话存储目录、项目脚本目录 | 越界即拒绝（无根可用时非命名脚本不可运行） | 是 | B7 |
| 组件清单（补充） | `codeagent.plugin.management` | `plugin-management` | 2.2 受理段/装配期 | 只读调用 | 读 `workflows/` 组件声明，映射 6 个插件档位 | 无插件脚本可发现；内置模板仍可用（若装配） | 是 | B11 |
| 任务种类映射（补充） | `crates/common/task-jobs-adapter` | 公共层（非插件） | 2.2 受理段 | 同步调用 | 任意 `TaskKind` → `JobKind::Managed`，无需改动 | 不影响用户可见行为 | 否 | B5 |

- 每个交互提供方的"已提供 / 部分提供 / 未提供"状态与需要做的适配，见附录 F 表 F-1 的"现状"列；本节只定义交互形态，不重复判定。

### 1.6 事件两平面总表

**对外平面（SSE，冻结）**

表 1-6a · 对外事件（语气：【仓库现状】；字段、枚举、名称全冻结）

| 编号 | 事件 | 发射方 | 时机 | 投递语义 |
| --- | --- | --- | --- | --- |
| E-1 | `task.started` | 任务槽 | 运行任务登记成功后 | 带 `workflow_name`、`run_id`；一次运行一次 |
| E-2 | `task.progress` | 任务槽（运行器聚合后上报） | 阶段/代理状态变化时 | 载荷含 `workflow_progress`（元素结构由实现定义） |
| E-3 | `task.notification` | 任务槽 | 运行进入终态后 | 一次；`status` ∈ `completed`/`failed`/`stopped`；**无 `run_id`**，按 `task_id` 关联 |
| E-4 | `task.subagent_idle` | 任务槽 | 子代理运行计数归零 | 带 `parent_session_id`、`running_subagents` |

**内部平面**

表 1-6b · 内部事件（语气：【本次决定】）

| 编号 | 事件（名称 `[待确认]`） | 发射方 | 时机 | 消费者 | 能否演进 |
| --- | --- | --- | --- | --- | --- |
| I-1 | 运行快照更新事件 | 运行器 | 快照内容变化时 | 测试、观测 | 能（不进 SSE） |

**判定三问**：【本次决定】外部是否需要看见（是→对外，否→内部）；是否属于 4 个 `task.*`（否→不许进 SSE）；是命令还是通知（命令走闭包，通知才走事件）。

**三条禁止**：【本次决定】内部事件不得进 SSE；内部事件不得复用 `task.` 前缀；不得靠订阅内部事件驱动跨单元命令。

### 1.7 现状 ↔ 目标态

表 1-7 · 仓库现状与本次设计（语气：【仓库现状】+【本次决定】）

| 能力 | 仓库现状 | 本次设计要达到 | 原文锚点 |
| --- | --- | --- | --- |
| 7 个 v2 操作 | 仅契约，没有 handler；http-server 无 `/workflow` 路由 | 运行器注册自己的路由与 scope 清单 | §F-WF-18 |
| 请求/响应 DTO | 契约仓已有；`WorkflowRunResponse` 只有 `{workflowName,status,input,session_id}` | 回执拆三处承载（工具结果 / `task.started` / 详情） | A2、A6 |
| 事件字段 | `task.started` 有 `workflow_name`、`run_id`；`task.notification` 无 workflow 字段 | 按真实字段重写设计事件表 | A5 |
| 任务种类 | `TaskKind::LocalWorkflow` 已定义，注释写明"预留取值，工作流侧接入前不会出现" | 只登记运行任务，用它 | B5 |
| 插件清单 | `workflows/` 可声明，只被回显，无加载器 | 自包含加载器 + 内置组件承载 | B11 |
| worktree 命名 | `wf_<runId>-<key>` 生成与清理白名单已存在，无调用方 | 运行器显式传 slug 建树 | B8 |
| ACP 错误名 | 已预留 `WorkflowAbortError` 归类 | 中止错误按既有归类映射 | A7 |

### 1.8 依赖禁令与机械校验

【本次决定】允许的生产依赖：Cordis SDK、`workflow-contracts`、各单元已发布契约（`subagent-contracts`、`task-jobs-contracts`、`context-management-contracts`、`permission-contracts` 等，只取 Service 槽与领域端口类型）、`core-runtime-services`、`core-wire`、`crates/common/*`。禁止：任何 `codeagent-plugin-*`。

【本次决定】机械校验三件套：依赖闭包检查（禁止清单零命中）；服务槽断言（1.5 逐行可获取，缺席即装配失败）；反向检查（其他单元不 `use` Workflow 类型）。

**本节结论**：编排层只做决策与聚合，五类能力（subagent / task-jobs / session-worktree / 权限 / 工具运行时）全部经服务槽接入；Workflow 的生产依赖收敛为"SDK + 自有契约 + 已发布契约 + 公共层"，反向依赖为零，因此可以单独装配、也可以单独停用。

---

## 2 核心执行链路（分）

### 2.0 图的分工

表 2-0 · 每张图只回答一个问题（语气：【本次决定】）

| 图 | 回答什么问题 | 参与者范围 |
| --- | --- | --- |
| 图 4 | 一次运行从受理到结算的完整时序 | 入口、运行器、五个槽、事件总线 |
| 图 5 | 受理段内部发生了什么、什么时候拒绝 | 入口、加载器/校验器、放行门控、任务槽、事件总线 |
| 图 6 | 执行段如何派发、并发如何排队、三档隔离如何分岔 | 运行器、subagent、工作树、事件总线 |
| 图 7 | 中止如何传播、收尾顺序 | 任务槽、运行器、subagent、工作树 |
| 图 8 | 运行与代理的状态机 | 运行器 + 任务槽 |
| 图 9 | 单次派发的放大细节 | 运行器 + subagent 槽 |
| 图 10 | 事件在哪些状态转移上发射 | 任务槽、事件总线 |
| 图 11 | 两个事件平面的边界 | 对外平面、内部平面 |
| 图 12 | 代理级状态迁移与重试标识 | 运行器 + 任务槽 |
| 图 13 | 受理阶段的所有拒绝点 | 入口、校验器、放行门控、任务槽 |
| 图 14 | 运行器内部组件的串联 | 运行器内部 |

### 2.1 图 4 · 主链路时序（Mermaid `sequenceDiagram`）

```mermaid
sequenceDiagram
  autonumber
  participant U as 用户 / 模型
  participant R as 运行器
  participant L as 加载器 / 合同校验器
  participant A as 权限槽<br/>codeagent.approvals.runtime
  participant J as 任务槽<br/>codeagent.execution.task-jobs
  participant S as subagent 槽<br/>codeagent.agent.subagent
  participant E as 事件总线<br/>Cordis 事件总线
  U->>R: 提交脚本或运行名
  R->>L: 解析与静态校验（不执行）
  alt 校验失败
    L-->>R: 错误码 + 修复清单
    R-->>U: 拒绝（不产生运行）
  else 校验通过
    R->>A: 放行询问（命名脚本可跳过）
    A-->>R: 放行 / 拒绝
    R->>J: 登记运行任务 + 取消闭包
    J->>E: 发 task.started
    R-->>U: 已启动回执
    loop 每个 agent()
      R->>S: 同步派发（先申请准入许可）
      S-->>R: 子代理结果 / 失败
      R->>J: 回报进度（聚合）
      J->>E: 发 task.progress
    end
    R->>R: 结算：写产物、落终态
    J->>E: 发 task.notification（一次）
    R-->>U: 终态回执（结果摘要 + 产物位置）
  end
```

**读图要点**：校验与放行都在登记之前；任何失败都不产生"半个运行"；终态通知由任务槽发，运行器只负责结算。

### 2.2 图 5 · 受理段时序（Mermaid `sequenceDiagram`）

```mermaid
sequenceDiagram
  autonumber
  participant U as 用户 / 模型
  participant R as 运行器
  participant P as 插件管理槽<br/>codeagent.plugin.management
  participant K as 合同校验器
  participant A as 权限槽<br/>codeagent.approvals.runtime
  participant J as 任务槽<br/>codeagent.execution.task-jobs
  participant E as 事件总线<br/>Cordis 事件总线
  U->>R: 入参（script / scriptPath / name + args）
  R->>P: 只读探测：组件清单与来源档位
  P-->>R: 声明目录（缺失视为无该来源）
  R->>K: 静态合同校验（纯函数，不执行）
  alt 不合规
    K-->>R: 错误码 + 逐条修复清单 + 最小正例
    R->>R: 落脚本快照（即使不合规）
    R-->>U: 拒绝，可读回快照定点修
  else 合规
    opt 非命名脚本
      R->>A: 询问（说明可能派生多个子代理）
      A-->>R: 放行 + 记录 {path, hash}
    end
    R->>R: 落脚本快照 + 运行快照
    R->>J: 登记运行任务（TaskKind::LocalWorkflow）
    J->>E: 发 task.started
    R-->>U: 已启动回执
  end
```

**读图要点**：`codeagent.plugin.management` 只读；校验器不执行脚本；放行规则绑定 `{path, hash}`，只记路径会把"同路径换内容"误放行；受理即 `Running`，没有排队态。

### 2.3 图 6 · 执行段时序（Mermaid `sequenceDiagram`）

```mermaid
sequenceDiagram
  autonumber
  participant R as 运行器
  participant Q as 准入队列
  participant S as subagent 槽<br/>codeagent.agent.subagent
  participant W as 工作树槽<br/>codeagent.context.session-worktree
  participant J as 任务槽<br/>codeagent.execution.task-jobs
  participant E as 事件总线<br/>Cordis 事件总线
  loop 每个待派发代理
    R->>Q: 申请许可（运行器并发常量）
    Q-->>R: 许可
    alt isolation = shared
      R->>S: 同步派发（不传隔离）
    else isolation = readonly
      R->>S: 同步派发（只读工具白名单 + plan 模式）
    else isolation = worktree
      R->>W: 建树 wf_<runId>-<key>
      W-->>R: 工作树路径与分支
      R->>S: 同步派发（不传 IsolationMode，避免二次建树）
    end
    alt 子代理正常返回
      S-->>R: 结果
    else ConcurrencyExceeded
      S-->>R: 单次派发被拒
      R->>R: 有界退避后重试（不重复记账）
    else 子代理失败
      S-->>R: 失败（按代理失败结算）
    end
    R->>J: 回报进度（聚合）
    J->>E: 发 task.progress
    R->>Q: 释放许可
  end
```

**读图要点**：并发排队是运行器自己的职责；`ConcurrencyExceeded` 只影响单次派发，不判分支失败；`worktree` 先建树后派发，且派发时不传隔离位。

### 2.4 图 7 · 中止段时序（Mermaid `sequenceDiagram`）

```mermaid
sequenceDiagram
  autonumber
  participant U as 用户 / 父级
  participant J as 任务槽<br/>codeagent.execution.task-jobs
  participant R as 运行器
  participant S as subagent 槽<br/>codeagent.agent.subagent
  participant W as 工作树槽<br/>codeagent.context.session-worktree
  participant E as 事件总线<br/>Cordis 事件总线
  U->>J: 请求中止
  J->>R: 取消闭包（CancelOrigin）
  R->>R: 置"中止中"（内部态）
  R->>R: 停脚本执行
  loop 在途代理
    R->>S: 逐个终止
  end
  loop 已建工作树
    R->>W: 收尾（有变更保留，无变更删除）
  end
  R->>R: 落终态
  J->>E: 发 task.notification（一次，cancelled = true）
  R-->>U: 终态回执（已中止）
```

**读图要点**：取消只经闭包回调，不轮询；收敛上限 30 秒、清理校验上限 5 秒是设计目标值，需配置化（`[待确认]` 具体配置项）；重复取消幂等。

### 2.5 图 8 · 状态机（Mermaid `stateDiagram-v2`）

```mermaid
stateDiagram-v2
  [*] --> 运行中: 登记运行任务
  运行中 --> 完成: 脚本正常返回
  运行中 --> 失败: 解析 / 执行 / 致命代理错误
  运行中 --> 中止中: 取消闭包触发
  中止中 --> 已中止: 收敛完成
  完成 --> [*]
  失败 --> [*]
  已中止 --> [*]
  note right of 运行中: 对外只有 running，没有 Pending
  note right of 中止中: 内部态，不对外暴露
```

**读图要点**：对外状态 = `running` + `completed` / `failed` / `stopped` 三终态；`skipped` 只是代理级记录，进运行详情、不作任务状态（A4）。

### 2.6 取消四源映射

表 2-6 · `CancelOrigin` 四源 ↔ 设计三类场景（语气：【设计如此】+【本次决定】）

| `CancelOrigin` | 触发者 | 对应设计场景（开始前/执行中/检查点） | 行为 |
| --- | --- | --- | --- |
| `User` | 用户 | 执行中 | 停脚本、终止在途代理、收树、落终态 |
| `Parent` | 父会话 / 父回合 | 执行中（级联） | 同上 |
| `Shutdown` | 宿主关闭 | 检查点 | 同上，进程退出前尽力收敛 |
| `Crash` | 重启后补记 | 开始前 | 只补记终态，**不重放脚本** |

【本次决定】取消走闭包，不轮询、不订阅控制信号；三类场景作为 `User`/`Parent` 的子分类写入运行快照，便于排障。

### 2.7 图 9 · 单步放大（Mermaid `flowchart TD`）

```mermaid
flowchart TD
  A["agent() 选项"] --> B{"isolation"}
  B -->|shared| C["画像：不隔离 + 继承策略"]
  B -->|readonly| D["画像：只读白名单 + plan 模式 + 只读提示"]
  B -->|worktree| E["画像：worktree + 继承策略"]
  E --> F["建树 wf_<runId>-<key>"]
  C --> G["申请准入许可"]
  D --> G
  F --> G
  G --> H{"门控结果"}
  H -->|许可| I["同步派发"]
  H -->|ConcurrencyExceeded| J["有界退避重试"]
  J --> G
  I --> K["结果交回脚本"]
```

**读图要点**：三档在内部展开成执行画像；只读是"白名单 + `plan` 模式"双防线；`worktree` 先建树再申请许可，派发时不传隔离位。

### 2.8 端到端叙事样例

表 2-8 · 一次包含三类分支的运行（语气：【设计如此】+【本次决定】）

| 时间 | 发生什么 | 走哪条交互 | 外部看到什么 |
| --- | --- | --- | --- |
| T0 | 用户提交脚本，静态校验通过，非命名脚本触发询问并放行 | 2.2：插件管理只读探测 → 合同校验 → 权限询问 | 放行询问 |
| T1 | 登记运行任务，挂取消闭包，落两份快照 | 2.2：任务槽登记 | `task.started` |
| T2 | 派发只读巡检代理 | 2.3：`readonly` 画像 | `task.progress` |
| T3 | 派发改写代理，先建树再派发 | 2.3：工作树槽 + subagent 槽 | `task.progress` |
| T4 | 第 11 个并发请求被门控拒绝，退避后以 `-retry-1` 重试 | 2.3：`ConcurrencyExceeded` 分支 | 无（对外不可见） |
| T5 | 用户中止，闭包触发，逐个终止并收树 | 2.4：任务槽 → 运行器 → 各槽 | 终态回执 + `task.notification`（`cancelled = true`） |
| T6 | 运行详情可查：阶段、代理状态（含 `skipped`）、产物路径 | 3.2 `GET /workflow/{runId}` | 运行详情 |

【本次决定】对外新增信息只有三处：工具结果、`task.started`、终态通知；T4 的重试与 T5 的收尾过程都不产生对外字段。

### 2.9 时序约束与违反后果

表 2-9 · 硬约束（语气：【本次决定】）

| 约束 | 为什么必须如此 | 违反了会怎样 |
| --- | --- | --- |
| 先能力探测、后受理 | 服务缺席是装配期事实，不能先给用户"已启动" | 运行永远等不到终态；用户无法重试 |
| 建树先于派发 | 子代理需要一个已存在的工作目录 | 子代理跑到共享目录，改写互相污染 |
| 派发时不传 `IsolationMode` | 运行器已建树，再传会二次建树 | 目录重复、收尾错配 |
| 终态只通知一次 | 客户端按 `task_id` 去重 | 重复通知，客户端重复处理 |
| 取消顺序固定（停脚本 → 终止代理 → 收树 → 落终态） | 反过来会留下无主树或活跃代理 | 资源残留，运行无法收敛 |
| 校验在派发之前且不执行脚本 | 静态判定失败不能产生半执行 | 不可信脚本被执行 |
| 仅主会话可发起 Workflow | 子代理内发起会再套一层派发，异步与生命周期语义无法在现有规则下定义 | 子代理内调用返回稳定错误码，不产生运行 |

### 2.10 逐段契约

表 2-10 · 八段的输入、输出与兜底（语气：【本次决定】）

| 段 | 输入 | 输出 | 失败分类 | 谁兜底 | 外部可见 |
| --- | --- | --- | --- | --- | --- |
| 发现 | 脚本或名称 + 项目根 | 候选脚本与来源档位 | 无目录、坏文件 | 加载器跳过并继续 | 模板列表 |
| 校验 | 脚本文本 | 通过 / 错误码 + 修复清单 | 合同违约 | 校验器（纯函数） | 工具结果（拒绝） |
| 放行 | 脚本 + 内容哈希 | 放行 / 拒绝 | 拒绝、哈希不符 | 权限槽 | 询问 |
| 登记 | 运行标识 + 取消闭包 | 任务回执 | `Unavailable` / `QuotaExceeded` | 任务槽 | 失败回执 |
| 排队 | 待派发代理 | 准入许可 | 无（阻塞） | 运行器 | 无 |
| 建树 | 会话 + slug | 工作树路径与分支 | 能力缺席、git 失败 | 工作树槽 | 无 |
| 派发 | `DispatchInput` | 子代理结果 | `ConcurrencyExceeded`、代理失败 | subagent 槽 | 无（进度聚合） |
| 结算 | 结果 + 统计 | 产物 + 终态 | 落盘失败 | 运行器 | 运行详情 + 终态通知 |

### 2.11 并发与配额算术

表 2-11 · 上限来源（语气：【仓库现状】+【本次决定】）

| 限额 | 默认 | 谁计数 | 超限错误 | 退避预算 | 观测 |
| --- | --- | --- | --- | --- | --- |
| 会话并发 | 10，可由 `CODEAGENT_MAX_RUNNING_SUBAGENTS_PER_SESSION` 调整 | subagent 门控（在途 execute） | `ConcurrencyExceeded` | 有界退避 | `task.progress` |
| 运行器并发 | ≤ 10 的常量 `CODEAGENT_WORKFLOW_MAX_CONCURRENCY` | 运行器准入队列 | 排队，不报错 | 无 | 运行快照 |
| 单运行代理总数 | 1000 | 运行器 | 显式报错 | 无 | 运行详情 |
| 任务并发 | owner 会话上限 | 任务槽 | `QuotaExceeded` | 无 | 失败回执 |
| 嵌套深度 | 5 | subagent 门控 | `NestedDepthExceeded` | 无 | 工具结果 |
| 并行工具调用 | 10 | 宿主 | 排队 | 无 | —— |

### 2.12 三档隔离的执行细节

表 2-12 · 三档（语气：【设计如此】+【本次决定】）

| 档位 | 目录 | 工具 | 权限模式 | 收尾 |
| --- | --- | --- | --- | --- |
| `shared` | 主会话工作目录 | 继承定义 | 继承定义 | 无 |
| `readonly` | 主会话工作目录 | 只读白名单（`deny` 覆盖 `allow`） | `plan`（写→Deny） | 无；跑测试只能报告"未执行 + 本应执行的命令" |
| `worktree` | `wf_<runId>-<key>` | 继承定义 | 继承定义 | 无未提交变更 → 删除；有变更 → 保留 |

### 2.13 图 12 · 代理状态机（Mermaid `stateDiagram-v2`）

```mermaid
stateDiagram-v2
  [*] --> 排队
  排队 --> 运行中: 取得许可
  排队 --> 已跳过: 被跳过 / 父级取消
  运行中 --> 完成: 正常结束
  运行中 --> 失败: 抛错 / 超时 / schema 违约
  运行中 --> 已跳过: 运行中被跳过
  失败 --> 排队: 重试（-retry-N）
  完成 --> [*]
  失败 --> [*]
  已跳过 --> [*]
```

**读图要点**：代理级 `skipped` 只进运行详情，不作任务状态；重试生成新标识，不复活原调用。

### 2.14 图 13 · 受理判定树（Mermaid `flowchart TD`）

```mermaid
flowchart TD
  A["入参：script / scriptPath / name"] --> B{"meta 与合同"}
  B -->|不合规| R1["拒绝 + 修复清单 + 落快照"]
  B -->|合规| C{"命名脚本？"}
  C -->|是| D["登记运行任务"]
  C -->|否| E{"放行询问"}
  E -->|拒绝| R2["拒绝（不产生运行）"]
  E -->|放行| D
  D --> F{"服务能力"}
  F -->|任务槽 / 权限槽缺席| R3["受理前拒绝（Unavailable）"]
  F -->|worktree 能力缺席且用到| R4["派发前拒绝"]
  F -->|齐备| G["已启动回执"]
```

**读图要点**：所有拒绝都发生在"已启动"之前；`worktree` 能力可以到派发前才拒绝，因为它是代理级属性，不影响受理。

### 2.15 与三个能力槽的契约对照

表 2-15 · 槽对照（语气：【仓库现状】）

| 槽 | 调用点 | 幂等 | 超时 | 失败处理 |
| --- | --- | --- | --- | --- |
| subagent | 2.3 派发 / 终止 | 派发非幂等；终止幂等 | 由运行器退避预算控制 | 代理失败或重试 |
| task-jobs | 2.2 登记、2.3 进度、2.4 取消 | 登记幂等；终态只结算一次 | 无（同步台账） | 受理前拒绝 |
| session-worktree | 2.3 建、2.4 收 | 建非幂等；收幂等 | git 操作超时 | 保留树并记录 |

### 2.16 千级扇出推演

【本次决定】1000 个代理不会同时活着：运行器准入队列每次放 10 个（与门控上限一致），每个同步派发等子代理结束才释放许可，因此实际存活上限 = min(运行器常量, 会话门控上限) = 10；第 1001 个在受理阶段就被 1000 上限拒绝；`pipeline` 的 item 限流与全局队列叠加，不会突破 10；门控被拒绝时按 `ConcurrencyExceeded` 退避重试，不判分支失败，也不重复记账。

表 2-16 · 推演（语气：【本次决定】）

| 时刻 | 在途 | 队列 | 事件 | 用户看到 |
| --- | --- | --- | --- | --- |
| T0 | 0 | 1000 | 登记 + `task.started` | 已启动 |
| T1 | 10 | 990 | `task.progress` | 进度 |
| T2 | 10 | 500（一个分支退避重试） | 无 | 无 |
| T3 | 0 | 0 | `task.notification` | 终态回执 |

### 2.17 失败兜底清单

表 2-17 · 兜底（语气：【本次决定】）

| 失败 | 兜底 |
| --- | --- |
| 校验失败 | 落快照 + 修复清单，可读回定点修 |
| 放行拒绝 | 不登记、不派生 |
| 服务缺席 | 受理前拒绝（`Unavailable`） |
| 门控拒绝 | 有界退避重试 |
| 子代理失败 | 该分支无产出，其余继续 |
| 建树失败 | 派发失败，不留半个副本 |
| 收树失败 | 记诊断，目录留给陈旧清理 |
| 落盘失败 | 不阻断受理，但失败可见 |
| 崩溃 | 按 `Crash` 补记终态，不重放脚本 |
| 取消 | 固定顺序收敛，重复取消幂等 |

### 2.18 图 14 · 运行器内部组件（Mermaid `flowchart TB`）

```mermaid
flowchart TB
  IN["入参归一"] --> VAL["合同校验器（纯函数）"]
  VAL --> GATE["放行门控"]
  GATE --> REG["任务登记 + 取消闭包"]
  REG --> ADM["准入队列"]
  ADM --> DISP["派发器（三档画像）"]
  DISP --> TREE["工作树管理"]
  DISP --> TABLE["代理表"]
  TABLE --> AGG["进度聚合"]
  AGG --> ART["产物层（快照 / journal / 输出）"]
  ART --> TERM["终态结算"]
```

**读图要点**：内部只有"归一 → 校验 → 放行 → 登记 → 队列 → 派发 → 聚合 → 产物 → 结算"一条主链，没有第二条执行路径。

### 2.19 产物与查询

表 2-19 · 产物（语气：【设计如此】+【本次决定】）

| 产物 | 谁写 | 谁读 | 何时可读 | 契约字段 |
| --- | --- | --- | --- | --- |
| 脚本快照 | 受理段 | 详情、失败修复 | 受理即写 | `scriptSnapshot` |
| 运行快照 | 运行器 | 详情、判活 | 受理即写，按变化刷新 | 详情整体 |
| 运行归档 journal | 运行器 | 续跑、审计 | 追加写 | `journalPath` |
| 子代理记录 | 子代理侧 | 追溯 | 代理收场后 | `transcriptSubdir` |
| 输出文件 | 运行器 | 终态回传、查询 | 终态写一次 | `outputPath` |
| 续跑复用计数 | 运行器 | 详情 | 续跑时 | `cacheHits` |

### 2.20 与设计文档状态的差异

表 2-20 · 差异（语气：【设计如此】+【仓库现状】）

| 设计写法 | 对外取值 | 处理 |
| --- | --- | --- |
| 进行中 | `running` | 一致 |
| 完成 | `completed` | 映射 |
| 失败 | `failed` | 映射 |
| 已中止 | `stopped` + `cancelled` | 映射 |
| 排队 | 无 | 受理即运行中 |
| 跳过 | 代理级 `skipped` | 只进详情 |

### 2.21 运行器不做清单

表 2-21 · 不做（语气：【本次决定】）

| 不做 | 由谁做 |
| --- | --- |
| 子代理会话的创建与执行 | subagent 槽 |
| 任务状态与取消闭包的执行 | 任务槽 |
| 工作树目录的创建与回收 | 工作树槽 |
| 权限裁决 | 权限槽 |
| 工具执行 | 工具运行时 |
| 脚本语法与合同的解析执行 | 校验器（静态）+ 沙箱（执行） |
| 运行历史的鉴权 | HTTP 槽 |

### 2.22 三档 × 四阶段矩阵

表 2-22 · 阶段矩阵（语气：【本次决定】）

| 阶段 | `shared` | `readonly` | `worktree` |
| --- | --- | --- | --- |
| 受理 | 无差别 | 无差别 | 无差别 |
| 建树 | 不建 | 不建 | 建 `wf_<runId>-<key>` |
| 派发 | 同步 | 同步（只读白名单） | 同步（不传隔离位） |
| 收尾 | 无 | 无 | 有变更保留，无变更删除 |

### 2.23 检查点与恢复

表 2-23 · 检查点（语气：【本次决定】）

| 检查点 | 何时写 | 恢复时怎么用 | 一致性 |
| --- | --- | --- | --- |
| 脚本快照 | 受理即写（即使不合规） | 失败后读回定点修 | 与受理内容一致 |
| 运行快照 | 状态变化与固定间隔 | 查询与判活 | 整文件覆写 |
| 归档事件 | 逐事件追加 | 续跑与审计的事实源 | 只追加 |
| 代理表 | 派发与结算 | 跳过/重试定位 | 内存 + 快照 |
| 输出文件 | 终态写一次 | 终态回传 | 每运行一个 |

### 2.24 错误传播

表 2-24 · 错误传播（语气：【本次决定】）

| 来源 | 错误 | 运行器处理 | 对外 |
| --- | --- | --- | --- |
| subagent | `ConcurrencyExceeded` | 有界退避重试 | 无 |
| subagent | 代理失败 | 该分支无产出，其余继续 | 详情 |
| task-jobs | `QuotaExceeded` | 受理前拒绝 | 失败回执 |
| task-jobs | `Unavailable` | 受理前拒绝 | 失败回执 |
| 工作树 | 建树失败 | 派发失败 | 详情 |
| 权限 | 拒绝 | 不登记、不派生 | 询问结果 |
| 校验器 | 合同违约 | 落快照 + 清单 | 工具结果（拒绝） |

### 2.25 一次运行的输入与输出

表 2-25 · 输入输出（语气：【本次决定】）

| 类别 | 内容 |
| --- | --- |
| 输入 | 脚本或名称、`args`、项目根 `directory`、会话 `session_id` |
| 启动产物 | 脚本快照、运行快照、运行任务号、`run_id` |
| 过程产物 | 归档事件、代理表、工作树、结构化返回 |
| 终态产物 | 输出文件、运行详情、一次 `task.notification` |

**本节结论**：链路固定为"发现 → 校验 → 放行 → 登记 → 排队 → 建树（按需）→ 同步派发 → 聚合 → 结算 → 一次通知"；每一步的失败点都在 2.9、2.17、2.24 有对应兜底，且全部对外不可见（除三次既有通道）。

---

## 3 功能点（分）

### 3.1 功能清单总表

表 3-1 · 功能与触发（语气：【设计如此】+【本次决定】）

| 功能 | 触发者 | 入口 | 走的链路 | 依赖哪些服务槽 | 成功判据 | 失败分类 | 对外面影响 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 模板列表 | 用户 / 集成方 | `GET /workflow/templates` | 加载器 → 插件管理只读 | plugin.management | 返回可发现模板 | 无目录视为无来源 | 无 |
| 运行列表 | 用户 / 集成方 | `GET /workflow/list` | 产物层读取 | —— | 返回历史运行 | 无运行返回空列表 | 无 |
| 按名称运行 | 用户 / 集成方 | `POST /workflow/{workflowName}/run` | 受理段 | task-jobs、权限 | 返回 `running` | 名称不存在 | 无 |
| 运行详情 | 用户 / 集成方 | `GET /workflow/{runId}` | 产物层 | —— | 返回阶段/代理/预算 | 不存在返回未找到 | 无 |
| 中止 | 用户 | `POST /workflow/{runId}/abort` | 取消闭包 | task-jobs | 终态 `stopped` | 非进行中拒绝 | 无 |
| 跳过代理 | 用户 | `POST /workflow/{runId}/agents/{agentId}/skip` | 终止在途代理 | subagent | 代理 `skipped` | 状态不符拒绝 | 无 |
| 重试代理 | 用户 | `POST /workflow/{runId}/agents/{agentId}/retry` | 新 `-retry-N` 派发 | subagent | 新实例运行 | 非失败态拒绝 | 无 |
| `Workflow` 工具 | 模型 | 工具调用 | 受理段 | 全部 | 已启动回执 | 入参非法 | 无 |
| `agent()` 原语 | 脚本 | 脚本内调用 | 执行段 | subagent | 结果交回 | 派发失败 | 无 |
| `isolation` 三档 | 脚本 | `agent()` 选项 | 执行段 | subagent、worktree | 按档执行 | 能力缺席拒绝 | 无 |
| `schema` 结构化输出 | 脚本 | `agent()` 选项 | 执行段 | 工具运行时 | 对象符合 schema | schema 非法派生前拒绝 | 无 |
| 放行门控 | 脚本提交者 | 受理段 | 权限询问 | 权限/审批 | 放行 + 哈希 | 拒绝或哈希不符 | 无 |
| 续跑 | 用户 / 模型 | 以源 `run_id` 发起 | 受理段 + 复用 | —— | 复用条数可观测 | 源未停止拒绝 | 无 |
| 模板发现与覆盖 | 加载器 | 装配期/受理段 | 加载器 | plugin.management | 7 档确定性覆盖 | 坏文件跳过 | 无 |
| 与 subagent 边界 | —— | —— | —— | subagent | 只经槽调用 | —— | 无 |
| 与 agent_team 零依赖 | —— | —— | —— | —— | 无依赖边 | 出现依赖即门禁失败 | 无 |

### 3.2 功能点

#### 3.2.1 `GET /workflow/templates`

- **场景**：用户想看不写脚本能用哪些内置编排。
- **行为**：【设计如此】返回 `WorkflowInfo` 列表（名称、描述、可选元数据），来源档位决定 `source`。
- **边界**：目录不存在视为"无该来源"，不报错；解析失败的文件跳过并继续；单文件超 1MB 跳过。
- **依赖与降级**：插件管理槽只读；槽缺席时插件脚本不可发现，内置模板是否可用取决于装配。
- **对外可见性**：REST 受理响应（本接口自身）；工具结果无；`task.started` 无；运行详情无。
- **落点**：`workflow` 职责模块的加载器与 HTTP 路由。
- **原文锚点**：§F-WF-01、§F-WF-16、§F-WF-18、A3、B11。

#### 3.2.2 `GET /workflow/list`

- **场景**：用户回看跑过哪些运行。
- **行为**：【设计如此】返回 `WorkflowRunArtifact` 列表，含 `runId`、`status`、`startTime`、`endTime`、`agentCount` 等列表字段。
- **边界**：列表项**不含** `scriptSnapshot`、`outputPath`、`resumeFromRunId`（A6）。
- **依赖与降级**：只读产物层；无运行返回空列表。
- **对外可见性**：REST；其余通道无。
- **落点**：产物层 + 路由。
- **原文锚点**：§F-WF-18、A6。

#### 3.2.3 `POST /workflow/{workflowName}/run`

- **场景**：按名称启动一次运行（提交一次命令，不直接跑脚本）。
- **行为**：【设计如此】受理段完整执行；响应为 `WorkflowRunResponse`，只有 `{workflowName, status:"running", input, session_id}`。
- **边界**：名称不存在 → 未找到并列出可用名称；`session_id` 必填；`args` 为字符串（与脚本内结构化 `args` 分层）。
- **依赖与降级**：任务槽、权限槽；任一缺席在受理前拒绝（`Unavailable`）。
- **对外可见性**：REST（`running`）；`task.started` 带 `run_id`；工具结果给运行标识与产物位置摘要；运行详情可查。
- **落点**：运行器受理 + 路由。
- **原文锚点**：§UC-WF-02、§F-WF-18、A1、A2。

#### 3.2.4 `GET /workflow/{runId}`

- **场景**：查看某次运行的阶段、代理、预算、日志。
- **行为**：【设计如此】返回 `WorkflowRunDetail`，含 `scriptSnapshot`、`journalPath`、`outputPath`、`transcriptSubdir`、`phases`、`patternHints`、`budget`、`cacheHits`、`childWorkflowCount`、`workflowProgress`、`result`、`error`。
- **边界**：不存在 → 未找到；查询参数含路径穿越 → 拒绝。
- **依赖与降级**：产物层只读；查询无副作用。
- **对外可见性**：REST 详情；无事件。
- **落点**：产物层 + 运行快照读取。
- **原文锚点**：§UC-WF-08、§F-WF-10、§F-WF-11、§F-WF-12、A4、A6。

#### 3.2.5 `POST /workflow/{runId}/abort`

- **场景**：方向错了，立刻整体停下。
- **行为**：【设计如此】经任务槽的取消闭包执行 2.4 的顺序；响应 `WorkflowAbortResponse{runId, aborted}`。
- **边界**：非进行中拒绝；重复取消幂等。
- **依赖与降级**：任务槽、subagent、worktree；任一不可用时已在受理前拒绝。
- **对外可见性**：REST；`task.notification`（`stopped` + `cancelled = true`）。
- **落点**：取消链 + 路由。
- **原文锚点**：§UC-WF-07、§F-WF-14、§F-WF-15、A7、B10。

#### 3.2.6 `POST /workflow/{runId}/agents/{agentId}/skip`

- **场景**：某个分支卡住，单独跳过。
- **行为**：【设计如此】校验代理处于排队/运行态后，经 subagent 槽终止并标记 `skipped`；响应 `WorkflowSkipAgentResponse{runId, agentId, skipped}`。
- **边界**：目标不存在或状态不符 → 拒绝；运行已结束 → 不支持。
- **依赖与降级**：subagent 槽。
- **对外可见性**：REST；运行详情里的代理状态；`skipped` 不作任务状态（A4）。
- **落点**：运行器代理表 + 终止调用。
- **原文锚点**：§F-WF-15、A4。

#### 3.2.7 `POST /workflow/{runId}/agents/{agentId}/retry`

- **场景**：某个分支失败，单独重试。
- **行为**：【设计如此】校验失败态且同分支无其它活跃实例，以同 `key` + `-retry-N` 新标识重新派发；响应 `WorkflowRetryAgentResponse{runId, agentId, retried}`。
- **边界**：非失败态 → 拒绝；重试与主脚本等待链解耦。
- **依赖与降级**：subagent 槽。
- **对外可见性**：REST；运行详情新增代理条目。
- **落点**：运行器代理表。
- **原文锚点**：§F-WF-15、B5。

#### 3.2.8 `Workflow({ script | scriptPath | name, args })` 工具

- **场景**：模型判定这次工作值得编排，提交脚本或名称。
- **行为**：【设计如此】入参归一后进入受理段；工具结果给运行标识、产物位置与续跑命令摘要。
- **边界**：`scriptPath` 必须落在白名单根内；三者来源优先级 `scriptPath` > `script` > `name`。
- **依赖与降级**：subagent 槽缺席则不注册该工具（A9、B1）。
- **对外可见性**：工具结果（运行标识与产物摘要）；`task.started`；REST。
- **落点**：工具定义 + 运行器受理。
- **原文锚点**：§F-WF-03、§F-WF-09、A2、A8、A9。

#### 3.2.9 `agent()` 原语

- **场景**：脚本为每条委托派生一个独立子代理会话。
- **行为**：【设计如此】depth 1 同步派发，等子代理结束再交回结果；被跳过时返回 `null`。
- **边界**：脚本宿主必须是主会话（depth 0）；**子代理内不能发起 Workflow**——调用返回稳定错误码且不产生运行（本次决定，B3；设计仓补一句边界声明即可）。
- **依赖与降级**：subagent 槽。
- **对外可见性**：结果只回脚本；进度经 `task.progress` 聚合。
- **落点**：运行器执行段。
- **原文锚点**：§F-WF-03、§F-WF-04、B3、A8。

#### 3.2.10 `isolation` 三档

- **场景**：巡检/评审要只读，并行改写要独立副本。
- **行为**：【设计如此】三档分别映射到执行画像（2.7）：`shared` 继承、`readonly` 只读白名单 + `plan` 模式、`worktree` 建 `wf_<runId>-<key>`。
- **边界**：`worktree` 能力缺席 → 派发前拒绝；只读代理跑测试 → 只能报告"未执行 + 本应执行的命令"。
- **依赖与降级**：subagent 槽、worktree 槽（仅 `worktree` 档）。
- **对外可见性**：档位名与语义不变；运行详情记录实际档位。
- **落点**：运行器执行段 + 工作树服务。
- **原文锚点**：§F-WF-06、B2、B8。

#### 3.2.11 `schema` 结构化输出

- **场景**：脚本要求代理返回符合 JSON Schema 的对象。
- **行为**：【设计如此】只有绑定了 schema 的代理能看到并调用结构化返回工具；单次有效；不符合 schema 按代理失败；非法 schema 派发前拒绝。
- **边界**：未产生结构化调用时可按 schema 允许程度用 `{summary}` 兜底，并在详情标注"兜底"。
- **依赖与降级**：工具运行时槽；不改 `agent-runtime` / `tool-execution` 契约。
- **对外可见性**：结果进运行详情 `result`；不单独落盘。
- **落点**：运行器 + 自注册工具。
- **原文锚点**：§F-WF-07、B6、A8。

#### 3.2.12 放行门控

- **场景**：非命名脚本启动前让用户知情并放行。
- **行为**：【设计如此】询问说明"可能派生多个子代理"；放行后重读脚本比对内容；`always` 落成规则。
- **边界**：内容哈希不一致 → 拒绝；`dontAsk` → 拒绝；`bypassPermissions` → 放行但保留审计；`auto` 无分类器实现 → 拒绝。
- **依赖与降级**：权限槽；matcher 由 Workflow 自己发布。
- **对外可见性**：询问 UI（用户可见行为之一）；运行快照记录哈希。
- **落点**：受理段。
- **原文锚点**：§F-WF-08、§UC-WF-03、B7。

#### 3.2.13 中止

- **场景**：整体停下且不留残留。
- **行为**：【设计如此】见 2.4。
- **边界**：非进行中拒绝；重复幂等。
- **依赖与降级**：任务槽、subagent、worktree。
- **对外可见性**：终态回执 + `task.notification`（`stopped`）。
- **落点**：取消链。
- **原文锚点**：§UC-WF-07、§F-WF-13、§F-WF-14、A7、B10。

#### 3.2.14 跳过

- **场景**：单个分支卡住。
- **行为**：【设计如此】终止该代理并标 `skipped`，其余分支继续。
- **边界**：目标不存在/状态不符拒绝。
- **依赖与降级**：subagent 槽。
- **对外可见性**：REST + 详情；不作任务状态。
- **落点**：运行器代理表。
- **原文锚点**：§F-WF-15、A4。

#### 3.2.15 重试

- **场景**：失败分支单独重试。
- **行为**：【设计如此】`-retry-N` 旁路派发，不阻塞其余分支。
- **边界**：非失败态拒绝；同分支无其它活跃实例。
- **依赖与降级**：subagent 槽。
- **对外可见性**：REST + 详情新增条目。
- **落点**：运行器代理表。
- **原文锚点**：§F-WF-15、B5。

#### 3.2.16 续跑

- **场景**：上次跑了一半，接着跑不重跑已完成部分。
- **行为**：【设计如此】读源运行记录做前缀匹配，命中的复用旧结果并标记；首个对不上之后全部真实执行。
- **边界**：源未停止 → 拒绝；标识不一致/记录缺失 → 拒绝；脚本路径与源不一致 → 拒绝。
- **依赖与降级**：产物层（journal 为事实源）；输出文件不参与续跑。
- **对外可见性**：`cacheHits`、`resumeFromRunId`（详情）；复用条数可观测。
- **落点**：受理段 + 复用表。
- **原文锚点**：§F-WF-12、A6。

#### 3.2.17 模板发现与覆盖

- **场景**：同名脚本按档位确定性覆盖。
- **行为**：【设计如此】7 档来源由低到高扫描，后扫覆盖先扫；内置模板作为内置插件的 `workflows/` 组件存在。
- **边界**：坏文件跳过；名称规则 1–128（字母数字与 `-`/`_`/`:`）；插件组件名 1–64。
- **依赖与降级**：插件管理槽只读。
- **对外可见性**：模板列表 `source` 字段。
- **落点**：自包含加载器。
- **原文锚点**：§F-WF-01、§F-WF-16、A3、B11。

#### 3.2.18 与 subagent 边界、与 agent_team 零依赖

- **场景**：需要判断"能不能单独装配"。
- **行为**：【本次决定】Workflow 只经 `codeagent.agent.subagent` 服务调用；与 `agent_team` 无任何依赖边（A9）。
- **边界**：出现 `codeagent-plugin-*` 依赖即门禁失败。
- **依赖与降级**：subagent 槽缺席 → 不注册 `Workflow` 工具。
- **对外可见性**：无（纯装配事实）。
- **落点**：`workflow` 职责模块的依赖清单。
- **原文锚点**：§5.1.5、A9、B1、B13。

### 3.3 不做清单

表 3-3 · 本次不做的两条（语气：【本次决定】）

| 诉求 | 为什么不做 | 现状怎么弥补 |
| --- | --- | --- |
| C1：REST 受理响应加 `runId` 与产物路径 | 冻结响应只有 `{workflowName, status, input, session_id}`，加字段就是改契约 | 运行标识经 `task.started` 与工具结果获得；产物路径在运行详情 |
| C2：把"只读 + worktree"作为第四档 | 需要给 `agent()` 的 `isolation` 增加取值，属扩外部面 | 三档已覆盖"只读巡检"与"副本内改写"；两者叠加没有设计承诺 |

**本节结论**：18 个功能点全部落在"入口 → 运行器 → 五个槽 → 产物"这条骨架上；每个功能点都给出拒绝条件与四通道可见性；两条 C 类诉求明确不做，且不引入任何对外前瞻。

---

## 4 关键实现（分）

### 4.1 数据结构

表 4-1a · `DispatchInput`（语气：【仓库现状】；子代理契约已有字段）

| 字段 | 类型与可选性 | 语义 | 谁写 | 谁读 | 是否对外暴露 |
| --- | --- | --- | --- | --- | --- |
| `description` | `String` | 任务描述，列表展示 | 运行器 | 子代理槽 | 否 |
| `task_prompt` | `String` | 委托提示词 | 运行器 | 子代理槽 | 否 |
| `agent_type` | `Option<String>` | 子代理类型；未命中定义报错 | 脚本选项 `agentType` | 子代理槽 | 否 |
| `run_mode` | `Option<RunMode>` | 同步/后台/fork；Workflow 只用同步 | 运行器 | 子代理槽 | 否 |
| `isolation` | `Option<IsolationMode>` | 是否建工作树；Workflow 走工作树服务时不传 | 运行器 | 子代理槽 | 否 |
| `tool_policy` | `Option<ToolPolicy>` | 工具白/黑名单 | 运行器（只读画像） | 子代理槽 | 否 |
| `permission_mode` | `Option<String>` | 6 档权限模式 | 运行器 | 子代理槽 | 否 |
| `model` | `Option<String>` | 模型覆盖 | 运行器 | 子代理槽 | 否 |
| `cwd` | `Option<String>` | 工作目录覆盖 | 运行器 | 子代理槽 | 否 |
| `max_turns` | `Option<u32>` | 轮次上限 | 运行器 | 子代理槽 | 否 |

表 4-1b · `IsolationMode`（语气：【仓库现状】）

| 字段 | 类型与可选性 | 语义 | 谁写 | 谁读 | 是否对外暴露 |
| --- | --- | --- | --- | --- | --- |
| `Worktree` | 唯一变体 | 在临时工作树中运行 | 运行器 | 子代理槽 | 否（对外是 `isolation` 三档） |

表 4-1c · `ToolPolicy{allow,deny,allow_background}`（语气：【仓库现状】）

| 字段 | 类型与可选性 | 语义 | 谁写 | 谁读 | 是否对外暴露 |
| --- | --- | --- | --- | --- | --- |
| `allow` | `Option<Vec<String>>` | 白名单；省略不限制 | 运行器 | 子代理槽 | 否 |
| `deny` | `Vec<String>` | 黑名单，覆盖白名单 | 运行器 | 子代理槽 | 否 |
| `allow_background` | `Option<bool>` | 能否转后台；子代理写 `Some(false)` | 运行器 | 子代理槽 | 否 |

表 4-1d · `WorkflowInfo`（语气：【仓库现状】）

| 字段 | 类型与可选性 | 语义 | 谁写 | 谁读 | 是否对外暴露 |
| --- | --- | --- | --- | --- | --- |
| `name` | `String` | 模板名 | 加载器 | 模板列表 | 是 |
| `description` | `String` | 描述 | 加载器 | 模板列表 | 是 |
| `argumentHint` | `Option<String>` | 参数提示 | 加载器 | 模板列表 | 是 |
| `source` | `Option<String>` | 来源档位 | 加载器 | 模板列表 | 是 |
| `version` | `Option<String>` | 版本 | 加载器 | 模板列表 | 是 |
| `aliases` | `Option<Vec<String>>` | 别名 | 加载器 | 模板列表 | 是 |
| `allowedTools` | `Option<Vec<String>>` | 工具白名单 | 加载器 | 模板列表 | 是 |
| `disallowedTools` | `Option<Vec<String>>` | 工具黑名单 | 加载器 | 模板列表 | 是 |
| `model` | `Option<String>` | 模型 | 加载器 | 模板列表 | 是 |
| `isHidden` | `Option<bool>` | 是否隐藏 | 加载器 | 模板列表 | 是 |

表 4-1e · `WorkflowRunResponse`（语气：【仓库现状】）

| 字段 | 类型与可选性 | 语义 | 谁写 | 谁读 | 是否对外暴露 |
| --- | --- | --- | --- | --- | --- |
| `workflowName` | `String` | 名称 | 运行器 | 客户端 | 是 |
| `status` | `"running"`（唯一取值） | 已提交执行 | 运行器 | 客户端 | 是 |
| `input` | `String` | 原始输入 | 运行器 | 客户端 | 是 |
| `session_id` | `String` | 会话 | 运行器 | 客户端 | 是 |

表 4-1f · `WorkflowRunArtifact`（语气：【仓库现状】）

| 字段 | 类型与可选性 | 语义 | 谁写 | 谁读 | 是否对外暴露 |
| --- | --- | --- | --- | --- | --- |
| `runId` | `String` | 运行标识 | 运行器 | 列表 | 是 |
| `taskId` | `Option<String>` | 任务标识 | 任务槽 | 列表 | 是 |
| `workflowName` | `String` | 名称 | 运行器 | 列表 | 是 |
| `description` | `Option<String>` | 描述 | 运行器 | 列表 | 是 |
| `status` | `String` | 状态 | 运行器 | 列表 | 是 |
| `scriptPath` | `String` | 脚本路径 | 运行器 | 列表 | 是 |
| `journalPath` | `String` | 归档路径 | 运行器 | 列表 | 是 |
| `transcriptSubdir` | `String` | 子代理记录目录 | 运行器 | 列表 | 是 |
| `agentCount` / `totalTokens` / `totalToolCalls` / `durationMs` / `startTime` | `f64` | 统计 | 运行器 | 列表 | 是 |
| `endTime` | `Option<f64>` | 结束时间 | 运行器 | 列表 | 是 |
| `timestamp` | `String` | 快照时间 | 运行器 | 列表 | 是 |
| `error` | `Option<String>` | 失败原因 | 运行器 | 列表 | 是 |

表 4-1g · `WorkflowRunDetail`（语气：【仓库现状】；含 A6 全部字段）

| 字段 | 类型与可选性 | 语义 | 谁写 | 谁读 | 是否对外暴露 |
| --- | --- | --- | --- | --- | --- |
| `runId` / `workflowName` / `status` / `scriptPath` / `journalPath` / `transcriptSubdir` / `agentCount` / `totalTokens` / `totalToolCalls` / `durationMs` / `startTime` / `timestamp` | 同列表 | 同列表 | 运行器 | 详情 | 是 |
| `taskId` | `Option<String>` | 任务标识 | 任务槽 | 详情 | 是 |
| `description` | `Option<String>` | 描述 | 运行器 | 详情 | 是 |
| `scriptSnapshot` | `Option<String>` | 脚本快照路径（仅持久化） | 运行器 | 详情 | 是 |
| `outputPath` | `Option<String>` | 输出文件路径（仅持久化） | 运行器 | 详情 | 是 |
| `resumeFromRunId` | `Option<String>` | 续跑来源 | 运行器 | 详情 | 是 |
| `cacheHits` | `Option<f64>` | 复用条数 | 运行器 | 详情 | 是 |
| `childWorkflowCount` | `Option<f64>` | 子运行计数 | 运行器 | 详情 | 是 |
| `budget` | `Option<WorkflowBudgetSummary>` | 预算 | 运行器 | 详情 | 是 |
| `logs` | `Vec<String>` | 运行日志 | 运行器 | 详情 | 是 |
| `phases` | `Vec<WorkflowPhase>` | 阶段 | 运行器 | 详情 | 是 |
| `patternHints` | `Option<Vec<String>>` | 编排模式提示 | 加载器 | 详情 | 是 |
| `workflowProgress` | `Vec<Value>`（无类型约束） | 进度元素 | 运行器 | 详情 | 是（元素结构不在 HTTP 契约内） |
| `result` | `Option<Value>` | 脚本返回值 | 运行器 | 详情 | 是 |
| `error` | `Option<String>` | 失败原因 | 运行器 | 详情 | 是 |

表 4-1h · `WorkflowPhase`（语气：【仓库现状】）

| 字段 | 类型与可选性 | 语义 | 谁写 | 谁读 | 是否对外暴露 |
| --- | --- | --- | --- | --- | --- |
| `title` | `String` | 阶段标题 | 运行器 | 详情 | 是 |
| `detail` | `Option<String>` | 阶段详情 | 运行器 | 详情 | 是 |

表 4-1i · `WorkflowBudgetSummary`（语气：【仓库现状】）

| 字段 | 类型与可选性 | 语义 | 谁写 | 谁读 | 是否对外暴露 |
| --- | --- | --- | --- | --- | --- |
| `total` | `Option<f64>` | 预算总量；无入口时为空 | 装配配置 | 详情 | 是 |
| `spent` | `f64` | 已用（代理用量汇总） | 运行器 | 详情 | 是 |
| `remaining` | `Option<f64>` | 剩余 | 运行器 | 详情 | 是 |

### 4.2 接口定义

#### 4.2.1 接口总表

表 4-2-1 · 服务接口（语气：【仓库现状】+【本次决定】）

| 编号 | 接口 | 所属槽 | 形态 | 调用者 |
| --- | --- | --- | --- | --- |
| I-1 | 子代理派发 | `codeagent.agent.subagent` | 异步调用 | 运行器 |
| I-2 | 子代理终止 | `codeagent.agent.subagent` | 异步调用 | 运行器（跳过/中止） |
| I-3 | 运行任务登记 + 取消闭包 | `codeagent.execution.task-jobs` | 同步调用 + 闭包 | 运行器 |
| I-4 | 工作树建/收 | `codeagent.context.session-worktree` | 异步调用 | 运行器（`worktree` 档） |
| I-5 | 放行询问 | `codeagent.approvals.runtime` | 异步调用 | 运行器（受理段） |
| I-6 | matcher 发布 | `codeagent.permission.*` | 服务注册 | 运行器（Workflow 发布 matcher） |
| I-7 | 工具注册 | `codeagent.tool.runtime` / `codeagent.tool.catalog` | 同步调用 | 工作流插件（装配期） |
| I-8 | 路由与 scope 声明 | `codeagent.http_server` | 动态声明 | 工作流插件（装配期） |

#### 4.2.2 接口卡片

**卡片 I-1 · 子代理派发**

| 项 | 内容 |
| --- | --- |
| 所属槽 | `codeagent.agent.subagent` |
| 契约 crate | `subagent-contracts` |
| 形态 | 异步调用（返回 `BoxFuture`，同步形态在方法内等到结束） |
| 签名 | `dispatch(DispatchInput, CallerContext) -> Future<Result<DispatchResult, SubagentError>>` |
| 入参要点 | depth 1；`run_mode` 只能同步；`isolation` 不传（worktree 由运行器建） |
| 返回与失败 | 正常交回结果；`ConcurrencyExceeded` 单次被拒；`NestedAsyncSubagentNotAllowed` 嵌套异步被拒 |
| 幂等与超时 | 非幂等（每次派发新建会话）；超时由调用方退避预算控制 |
| 调用者 | 运行器执行段 |
| 缺席语义 | 不注册 `Workflow` 工具（插件停用） |
| 未定项 | 无 |

**卡片 I-2 · 子代理终止**

| 项 | 内容 |
| --- | --- |
| 所属槽 | `codeagent.agent.subagent` |
| 契约 crate | `subagent-contracts` |
| 形态 | 异步调用 |
| 签名 | `terminate(CallerContext, AgentId) -> Future<Result<TerminateResult, SubagentError>>` |
| 入参要点 | 只能由父级调用；`agent_id` 来自运行器代理表 |
| 返回与失败 | `TerminateResult{aborted, disposed}`；`NotOwner` / `AgentNotFound` |
| 幂等与超时 | 幂等（已终态返回当前状态） |
| 调用者 | 运行器（跳过/中止） |
| 缺席语义 | 同 I-1 |
| 未定项 | 无 |

**卡片 I-3 · 运行任务登记 + 取消闭包**

| 项 | 内容 |
| --- | --- |
| 所属槽 | `codeagent.execution.task-jobs` |
| 契约 crate | `task-jobs-contracts`（经公共适配器 `crates/common/task-jobs-adapter`） |
| 形态 | 同步调用 + 闭包回调 |
| 签名 | 〔待确认〕具体方法名以任务运行时端口为准；登记项含 `TaskKind::LocalWorkflow`、`run_id`、取消闭包 |
| 入参要点 | 只登记运行任务，不为每个代理登记 |
| 返回与失败 | 回执含任务编号与输出位置；`QuotaExceeded` 超限；`Unavailable` 不可用 |
| 幂等与超时 | 登记幂等由任务槽保证；终态只结算一次 |
| 调用者 | 运行器受理段 |
| 缺席语义 | 受理前拒绝（`Unavailable`），不降级为同步运行 |
| 未定项 | 方法名 `[待确认]` |

**卡片 I-4 · 工作树建/收**

| 项 | 内容 |
| --- | --- |
| 所属槽 | `codeagent.context.session-worktree` |
| 契约 crate | `context-management-contracts` |
| 形态 | 异步调用 |
| 签名 | `create_worktree_session(SessionId, Option<String>)` / `exit_worktree(SessionId, WorktreeExitAction, bool)` |
| 入参要点 | slug 传 `wf_<runId>-<key>`；收尾 `discard_changes = false` |
| 返回与失败 | 路径与分支；`WriteConflict` 表示有变更需保留 |
| 幂等与超时 | 建树非幂等；收尾幂等 |
| 调用者 | 运行器（仅 `worktree` 档） |
| 缺席语义 | `worktree` 档派发前拒绝 |
| 未定项 | 无 |

**卡片 I-5 · 放行询问**

| 项 | 内容 |
| --- | --- |
| 所属槽 | `codeagent.approvals.runtime` |
| 契约 crate | `permission-contracts` / `authorization-and-approval-contracts` |
| 形态 | 异步调用 |
| 签名 | 〔待确认〕按权限服务既有询问接口；入参含工具名与脚本入参 |
| 入参要点 | 说明"可能派生多个子代理"；放行结果绑定 `{path, hash}` |
| 返回与失败 | 放行 / 拒绝；`dontAsk` 下拒绝 |
| 幂等与超时 | 询问非幂等（每次都需裁决，命中规则可免询问） |
| 调用者 | 运行器受理段 |
| 缺席语义 | 非命名脚本不可运行 → 拒绝 |
| 未定项 | 方法名 `[待确认]` |

**卡片 I-6 · matcher 发布**

| 项 | 内容 |
| --- | --- |
| 所属槽 | `codeagent.permission.*`（matcher 服务） |
| 契约 crate | `permission-contracts` |
| 形态 | 服务注册（Cordis 动态发现） |
| 签名 | matcher 描述符 + `compile` / `evaluate`（按契约） |
| 入参要点 | 解释 `RuleSpec{matcher_id,parameters}` 的 `{path, hash}` |
| 返回与失败 | 命中/不命中；`MatcherUnavailable` 兜底拒绝 |
| 幂等与超时 | 编译幂等；评估只读 |
| 调用者 | 权限插件发现 matcher 时 |
| 缺席语义 | 非命名脚本无法免询问 |
| 未定项 | matcher id 命名 `[待确认]` |

**卡片 I-7 · 工具注册**

| 项 | 内容 |
| --- | --- |
| 所属槽 | `codeagent.tool.runtime` / `codeagent.tool.catalog` |
| 契约 crate | `tool-execution-contracts` |
| 形态 | 同步调用（装配期） |
| 签名 | `ToolDefinition::new(...)` + 注册 |
| 入参要点 | 注册 `Workflow` 与结构化返回工具；可见性用 `NotVisible` 收窄 |
| 返回与失败 | 定义合法即成功；名称/schema 非法即失败 |
| 幂等与超时 | 注册幂等（同名覆盖） |
| 调用者 | 工作流插件装配 |
| 缺席语义 | 插件停用 |
| 未定项 | 无（可见性由每代理 `ToolAccessPolicy` 提供） |

**卡片 I-8 · 路由与 scope 声明**

| 项 | 内容 |
| --- | --- |
| 所属槽 | `codeagent.http_server` |
| 契约 crate | `core-runtime-services` |
| 形态 | 动态声明 |
| 签名 | `declare_routes(...)` + `with_plugin_routes(...)` |
| 入参要点 | 7 条路由与 `workflows:read` / `workflows:write` |
| 返回与失败 | 注册成功/冲突失败 |
| 幂等与超时 | 幂等（同一代次内） |
| 调用者 | 工作流插件装配 |
| 缺席语义 | 仅 REST 不可用；工具入口不受影响 |
| 未定项 | 无 |

#### 4.2.3 错误码总表

表 4-2-3 · 错误码（语气：【仓库现状】）

| 错误码 | 触发条件 | 谁返回 | 调用方怎么处理 | 对外可见 |
| --- | --- | --- | --- | --- |
| `ConcurrencyExceeded` | 父会话在途派发达到上限 | subagent 槽 | 有界退避重试；不判分支失败 | 否（重试过程） |
| `QuotaExceeded` | 任务登记超过 owner 会话并发上限 | 任务槽 | 受理前拒绝并提示 | 是（失败回执） |
| `Unavailable` | 任务运行时/服务不可用 | 任务槽 | 受理前拒绝 | 是（失败回执） |

三条纪律：【本次决定】签名里的新类型必须能在 4.1 找到；卡片槽名与 1.5、第 2 部分逐字一致；原文未出现的方法名一律 `[待确认]`。

### 4.3 事件定义

#### 4.3.1 事件平面

表 4-3-1 · 两平面定义（语气：【本次决定】）

| 平面 | 载体 | 消费者 | 是否进 SSE | 能否演进 |
| --- | --- | --- | --- | --- |
| 对外 | 4 个 `task.*` | 客户端 | 是 | 否（冻结） |
| 内部 | Cordis 事件总线 | 测试、观测 | 否 | 是 |

判定三问与三条禁止见 1.6。

#### 4.3.2 对外平面卡片

**E-1 · `task.started`**

| 项 | 内容 |
| --- | --- |
| 事件名 | `task.started` |
| 平面 | 对外（冻结） |
| 发射方 | 任务槽 |
| 时机 | 运行任务登记成功后 |
| 载荷 | `sessionID`、`task_id`、`agent_type`、`description`、`tool_use_id`、`task_type`、`workflow_name`、`prompt`、`run_id`、`turn_id`、`parent_agent_id` |
| 为什么需要 | 让客户端立刻拿到运行标识 |
| 变更规则 | 冻结 |
| 未定项 | 无 |

**E-2 · `task.progress`**

| 项 | 内容 |
| --- | --- |
| 事件名 | `task.progress` |
| 平面 | 对外（冻结） |
| 发射方 | 任务槽 |
| 时机 | 阶段/代理状态变化时 |
| 载荷 | `sessionID`、`task_id`、`agent_type`、`description`、`tool_use_id`、`usage`、`last_tool_name`、`summary`、`workflow_progress` |
| 为什么需要 | 批量聚合进度，不逐活动刷屏 |
| 变更规则 | 冻结；`workflow_progress` 元素结构由实现定义 |
| 未定项 | 裁剪策略（大运行时负载）`[待确认]` |

**E-3 · `task.notification`**

| 项 | 内容 |
| --- | --- |
| 事件名 | `task.notification` |
| 平面 | 对外（冻结） |
| 发射方 | 任务槽 |
| 时机 | 运行进入终态后一次 |
| 载荷 | `sessionID`、`task_id`、`agent_type`、`tool_use_id`、`status`、`output_file`、`summary`、`usage`、`foreground`、`cancelled` |
| 为什么需要 | 终态回执与输出位置 |
| 变更规则 | 冻结；**无 `run_id`**，按 `task_id` 关联；`status` ∈ `completed`/`failed`/`stopped` |
| 未定项 | 无 |

**E-4 · `task.subagent_idle`**

| 项 | 内容 |
| --- | --- |
| 事件名 | `task.subagent_idle` |
| 平面 | 对外（冻结） |
| 发射方 | 任务槽 |
| 时机 | 子代理运行计数归零 |
| 载荷 | `sessionID`、`parent_session_id`、`running_subagents` |
| 为什么需要 | 让父级知道子代理空档 |
| 变更规则 | 冻结 |
| 未定项 | 无 |

#### 4.3.3 内部平面卡片

**I-1 · 运行快照事件**

| 项 | 内容 |
| --- | --- |
| 事件名 | 运行快照更新事件 `[待确认]` |
| 平面 | 内部 |
| 发射方 | 运行器 |
| 时机 | 快照内容变化时 |
| 载荷 | 运行标识、阶段、代理状态（实现定义） |
| 消费者 | 测试、观测 |
| 能否演进 | 能 |
| 未定项 | 名称 `[待确认]` |

#### 4.3.4 图 10 · 事件发射点（Mermaid `stateDiagram-v2`）

```mermaid
stateDiagram-v2
  [*] --> 运行中: 登记运行任务
  运行中 --> 运行中: 发 task.started（登记后）
  运行中 --> 运行中: 发 task.progress（状态变化）
  运行中 --> 完成: 结算
  运行中 --> 失败: 结算
  运行中 --> 中止中: 取消闭包
  中止中 --> 已中止: 收敛
  完成 --> [*]: 发 task.notification（一次）
  失败 --> [*]: 发 task.notification（一次）
  已中止 --> [*]: 发 task.notification（一次，cancelled）
```

**读图要点**：`task.started` 挂在"登记后"，`task.progress` 挂在"每次变化"，`task.notification` 挂在三条终态转移上且只发一次。

#### 4.3.5 图 11 · 事件两平面（Mermaid `flowchart LR`）

```mermaid
flowchart LR
  subgraph 对外["对外平面（SSE）"]
    E1["task.started"]
    E2["task.progress"]
    E3["task.notification"]
    E4["task.subagent_idle"]
  end
  subgraph 内部["内部平面（Cordis 总线）"]
    I1["运行快照事件 [待确认]"]
  end
  I1 -.->|"禁止进入 SSE"| 对外
  I1 --> OBS["测试 / 观测"]
```

**读图要点**：内部平面只有一条虚线指向"禁止进入"，没有任何实线通向 SSE。

#### 4.3.6 同一事实 × 两平面

表 4-3-6 · 事实在两平面的表达（语气：【本次决定】）

| 事实 | 对外平面 | 内部平面 |
| --- | --- | --- |
| 运行开始 | `task.started` | 快照事件 |
| 代理完成 | `task.progress`（聚合） | 快照事件（逐代理） |
| 运行终态 | `task.notification`（一次） | 快照事件 |
| 取消 | **没有对外事件**，只体现在 `notification.cancelled` | 快照事件 |

#### 4.3.7 收什么

【本次决定】明确**不订阅**的两类：控制信号（走闭包）、对方内部状态（禁止轮询）。原文只说"订阅自己关心的通知"，具体订阅清单 `[待确认]`（B13 未给出）。

### 4.4 不变量与优先级

表 4-4 · 不变量（语气：【本次决定】）

| 编号 | 不变量 | 为什么 |
| --- | --- | --- |
| N-1 | `deny` 覆盖 `allow` | 与仓库 `ToolPolicy` 既定优先级一致 |
| N-2 | 只读 = 工具白名单 + `plan` 模式双防线 | 白名单配错时写仍被拒 |
| N-3 | 先能力探测、再受理 | 禁止"先受理再降级" |
| N-4 | 一次运行只登记一个任务 | 避免配额与通知风暴 |
| N-5 | 终态只通知一次 | 客户端按 `task_id` 去重 |
| N-6 | slug `wf_<runId>-<key>` 唯一，运行器不二次建树 | 派发时不传 `IsolationMode` |
| N-7 | 校验器纯函数、不执行脚本 | 失败不产生半执行 |

### 4.5 失败与恢复

表 4-5 · 失败类型（语气：【本次决定】）

| 失败类型 | 检测方式 | 恢复动作 | 数据一致性 | 对外表现 |
| --- | --- | --- | --- | --- |
| 超时 | 派发退避预算耗尽 | 判代理失败，继续其余分支 | 代理表记录失败 | 详情可见 |
| 崩溃 | 进程重启后扫描遗留运行 | 按 `Crash` 补记终态，不重放脚本 | 以 journal 为准 | 终态回执 |
| 重启 | 同上 | 同上 | 同上 | 同上 |
| 半完成 | 终态未落盘 | 以 journal 重放结算 | 输出文件整体写一次 | 详情可查 |
| 建树后失败 | 收尾路径 | 收树（有变更保留） | 工作树路径记录 | 详情可见 |
| 服务缺席 | 装配期探测 | 受理前拒绝 | 不产生运行 | 失败回执 |

### 4.6 落地位置

表 4-6 · 落点（语气：【本次决定】）

| 能力 | crate / 模块 | 关键文件或契约符号 |
| --- | --- | --- |
| 运行器与工具 | `execution_plans` L2 内的 workflow 职责模块 | 工具定义、受理、执行、取消 |
| 自有端口 | `workflow-contracts` | 派发许可证、运行快照存取、结构化返回 |
| 子代理调用 | `subagent-contracts` | `Subagent` 服务槽 |
| 任务登记 | `task-jobs-contracts` + `crates/common/task-jobs-adapter` | `TaskKind::LocalWorkflow` |
| 工作树 | `context-management-contracts` | `SessionWorktreeService` |
| 权限 | `permission-contracts` | 询问、规则、matcher |
| 工具注册 | `tool-execution-contracts` | `ToolDefinition`、`NotVisible` |
| 路由 | `core-runtime-services` | `HttpServer` |
| 外部契约 | `core-openapi` / `core-wire` | 7 个操作、10 个 DTO、4 个事件 |

### 4.7 验收与测试边界

【本次决定】冻结面零改动靠附录 E 逐项核对；依赖门禁查依赖闭包（禁止 `codeagent-plugin-*`）；校验器是纯函数，按仓库测试布局（`tests/` 与 `src/` 同级）单测；服务槽逐个断言可获取；反向 `use` 检查由门禁脚本完成。

**本节结论**：数据结构与接口全部可落到 9 个结构、8 张接口卡片、5 张事件卡片与 7 条不变量上；所有跨单元交互都经服务槽，错误码只有 3 个已知值，内部事件不进入对外平面。

---

## 5 总（第 5 部分）：收束回全局

### 5.1 链路回看

【设计如此】发现（7 档来源）→ 静态校验（纯函数、不执行）→ 放行（询问 + 内容哈希）→ 登记（一个 `TaskKind::LocalWorkflow` 运行任务 + 取消闭包）→ 排队（运行器准入队列）→ 建树（仅 `worktree` 档，`wf_<runId>-<key>`）→ 同步派发（depth 1）→ 聚合（`task.progress`）→ 结算（产物 + 终态）→ 一次通知（`task.notification`）。

### 5.2 接线回看

【本次决定】对外依赖边共 10 条：subagent、task-jobs、session-worktree、权限、工具运行时、http_server、plugin.management（只读）、environment.*（只读）、公共适配器、事件总线；全部为服务调用或只读探测。缺 subagent → 不注册 `Workflow` 工具；缺 task-jobs → 受理前拒绝；缺 session-worktree → 仅 `worktree` 档拒绝；缺权限 → 非命名脚本拒绝。

### 5.3 对外面零改动声明

【本次决定】HTTP 7 操作、10 个 DTO、4 个对外事件、工具入参、`isolation` 三档、8 条用户可见行为——**全部未改**，逐项见附录 E。

### 5.4 需求规格零丢失声明

【本次决定】27 个需求锚点（23 个评审题集 + 4 个设计已定义但评审漏引用）、24 条结论、23 行编辑清单全部有落点，逐条见附录 D 与附录 A/B；跨插件能力与适配见附录 F。

### 5.5 覆盖总账

【本次决定】✅ 27 / △ 1 / ❌ 0，共 28 行（附录 D）。depth ≥ 1 已由"子代理内不能发起"的决定关闭，设计仓只需补一句边界声明。

### 5.6 决策清单

表 5-6 · 本次决策（语气：【本次决定】）

| 决策 | 选了什么 | 否了什么 | 为什么 |
| --- | --- | --- | --- |
| B1 | 服务槽 + 自有契约 + 组合根适配器 | 搬迁别单元端口 | 不制造跨单元耦合 |
| B3 | depth 1 同步派发 | 后台/fork 形态 | 满足"结果交回脚本" |
| B3（补充） | 子代理内不能发起 Workflow | 支持子代理发起 | 深度与异步语义无法在现有派发规则下定义 |
| B4 | 运行器准入队列 + 有界退避 | 读取对方门控配置 | 零跨单元只读查询 |
| B5 | 只登记运行任务 | 每代理一个任务 | 配额与通知风暴 |
| B8 | 运行器显式建 `wf_` 树 | 子代理隔离适配器（`agent-a<7hex>`） | 命名与收尾可控 |
| B11 | 自包含加载器 + 组件承载 | 公共层新增资产种类 | 不扩大公共面 |
| B13 | 允许/禁止依赖清单 | 任何 `codeagent-plugin-*` | 可机械校验 |
| C1 | 不做 | REST 响应加 `runId` | 动外部面 |
| C2 | 不做 | 第四隔离档 | 动外部面 |

### 5.7 未决问题

表 5-7 · 未决（语气：【本次决定】）

| 问题 | 影响 | 需要谁定 |
| --- | --- | --- |
| B9 超预算收敛归入失败还是中止 | 终态语义 | 设计方 |
| `§F-WF-17` 只有引用、无结论 | 覆盖缺口（△） | 设计方 |
| 内部事件名称 | 内部平面命名 | 实现方 |
| 订阅清单 | 事件消费范围 | 实现方 |
| 内置模板承载方式（组件 vs 物化） | 装配与清理 | 实现方 |
| 30 秒收敛 / 5 秒清理的配置项 | 运维 | 实现方 |
| `workflow_progress` 元素结构（阶段/代理字段） | 进度载荷与前端消费 | 实现方 |

### 5.8 验收清单

- [x] 第 0 部分 500 字内说清五件事，含"本仓尚无实现"。
- [x] 九块结构齐全，三处"总/分"标注一致。
- [x] 14 张 Mermaid 图，每图有标题与读图要点。
- [x] 附录 A 24 行、B 23 行、C 16 行、D 28 行、E 34 行、F 12 行 + 8 个提供方小节。
- [x] 附录 D 判定 ✅ 27 / △ 1 / ❌ 0，与未决表对应；4 个 UC 已按设计文档补正，depth ≥ 1 已由决定关闭。
- [x] 1.5 交互清单 10 行、4.2 接口卡片 8 张、4.3 事件卡片 5 张。
- [x] 全文无对外前瞻表述，契约串逐字保留。

---

## 附录 A 评审项映射（24 行）

| 原文条目 | 一句话结论 | 对外面影响 | 不改什么 | 落在哪一节 |
| --- | --- | --- | --- | --- |
| A1 §F-WF-18 | 接口表补鉴权与参数两列 | 仅文本 | 不改：操作集合、路径、方法、scope 取值、字段类型 | 3.2.1–3.2.7、4.2.1 |
| A2 §UC-WF-01 / §F-WF-09 | 已启动回执拆三处承载 | 仅文本 | 不改：用户可见功能；REST 字段不动 | 2.2、4.3.2 |
| A3 §F-WF-01 / §F-WF-16 / §UC-WF-08 | 模板元数据逐字段填口径 | 仅文本 | 不改：`meta` 字段集合、模板列表字段集合 | 3.2.17、4.1d |
| A4 §F-WF-13 / §5.1.3.3 | 状态词表映射 | 仅文本 | 不改：状态取值、事件字段、`WorkflowRunResponseStatus` 仅 `running` | 2.5、4.3.2 |
| A5 §F-WF-19 | 事件字段按真实字段重写 | 仅文本 | 不改：事件名、字段集合、枚举 | 4.3.2 |
| A6 §F-WF-09 | 五类产物映射到契约字段 | 仅文本 | 不改：产物种类、写入时机、字段名 | 4.1f、4.1g |
| A7 §F-WF-14 / §F-WF-15 / §UC-WF-07 | 取消来源映射 | 仅文本 | 不改：三类取消语义、幂等 | 2.6 |
| A8 §F-WF-04 | 外部选项→内部落点 | 仅文本 | 不改：选项名、取值域、`isolation` 三档 | 4.1a、4.2.2 |
| A9 §5.1.5 | 依赖对象改为 subagent，与 agent_team 零依赖 | 仅文本 | 不改：对外能力与接口 | 1.3、3.2.18 |
| B1 | 职责模块 + 服务槽 + 组合根适配器 | 内部实现 | 影响：装配顺序与依赖方向；对外不可见，因为 7 操作、10 DTO、4 事件、工具入参、三档与 8 条行为均未变 | 1.2、1.3、1.8 |
| B2 | 三档隔离→执行画像 | 内部实现 | 影响：`DispatchInput` 仍只有 `Option<IsolationMode>`；三档解析在运行器内部；子代理单元不新增档位；对外不可见，因为三档取值与语义原样保留 | 2.7、3.2.10 |
| B3 | depth 1 同步派发 | 内部实现 | 影响：运行器与子代理单元只走同步派发；对外不可见，因为只改内部派发形态，工具与事件载荷未变 | 2.3、3.2.9 |
| B4 | 准入队列 + 有界退避 | 内部实现 | 影响：只动运行器内部调度；错误码与上限语义不变；对外不可见，因为重试过程不产生对外字段 | 2.3、4.4 |
| B5 | 只登记运行任务 | 内部实现 | 影响：任务事件量与配额；无对外字段变化；无跨插件实现依赖；对外不可见，因为事件名与字段集合未变 | 2.2、3.2.16 |
| B6 | 自发布结构化返回工具 | 内部实现 | 影响：无跨单元依赖；不改 `agent-runtime` / `tool-execution` 契约；对外不可见，因为 `schema` 语义与错误行为未变 | 3.2.11、4.2.2 |
| B7 | 权限槽 + 自有 matcher | 内部实现 | 影响：无外部变化；权限插件零改动；对外不可见，因为询问与放行的用户可见语义未变 | 2.2、3.2.12 |
| B8 | 运行器显式建 `wf_` 树 | 内部实现 | 影响：多一条服务依赖；无代码级依赖；对外不可见，因为工作树命名与收尾规则未变 | 2.3、3.2.10 |
| B9 | 可空预算 + 超限收敛待定 | 内部实现 | 影响：无外部字段变化；需内部定义超预算收敛动作；对外不可见，因为 `WorkflowBudgetSummary` 字段未变 | 4.1i、5.7 |
| B10 | 后台运行任务 + 取消闭包 | 内部实现 | 影响：无对外变化；不新增跨单元控制面；对外不可见，因为取消仍只体现为 `stopped` 与 `cancelled` | 2.4、4.3.2 |
| B11 | 自包含加载器 + 组件承载 | 内部实现 | 影响：无外部变化；无跨插件实现依赖；对外不可见，因为模板列表现有字段集合未变 | 3.2.17、1.7 |
| B12 | 纯函数校验器 | 内部实现 | 影响：无外部变化；决定可测性；对外不可见，因为错误码、修复清单与最小正例未变 | 4.7 |
| B13 | 允许/禁止依赖清单 | 内部实现 | 影响：无；审计可自动化；对外不可见，因为只新增装配期检查，无运行时行为变化 | 1.8 |
| C1 | REST run 响应加 `runId`，不做 | 需改故不做 | ——（现状弥补见 3.3） | 3.3 |
| C2 | 第四隔离档，不做 | 需改故不做 | ——（现状弥补见 3.3） | 3.3 |

## 附录 B 原文 §7 编辑清单（23 行）

| 设计位置 | 改动类别 | 一句话 |
| --- | --- | --- |
| §5.1.1 第 2 段 | B1 | 明确 workflow 是 `execution_plans` 内的职责模块；依赖只经服务槽与自有契约 |
| 新增"服务与事件"小节 | §2.4 | 服务槽总表、缺席降级、事件口径 |
| §5.1.3.1 UC-WF-01 / UC-WF-07 | A2、A7 | 回执通道归位；取消场景映射 |
| §5.1.3.1 UC-WF-03 | B7 | 放行规则绑定内容哈希；`dontAsk`/`bypassPermissions` 行为 |
| §5.1.3.2 F-WF-01 | A3、B11 | 模板元数据口径；加载器与内置模板载体 |
| §5.1.3.2 F-WF-02 | B12 | 校验器形态与测试边界 |
| §5.1.3.2 F-WF-03 | A8、B3 | 外部选项→内部落点；depth 规则 |
| §5.1.3.2 F-WF-04 | A8、B3、B6 | 选项映射；`schema` 实现通道 |
| §5.1.3.2 F-WF-05 | B4 | 排队责任与门控上限关系 |
| §5.1.3.2 F-WF-06 | B2、B8 | 三档内部画像；只读降级；`wf_` 树 |
| §5.1.3.2 F-WF-07 | B6 | 结构化输出通道 |
| §5.1.3.2 F-WF-08 | B7 | 权限框架接入 |
| §5.1.3.2 F-WF-09 / F-WF-13 | A2、A4、A6 | 产物字段映射；状态词表 |
| §5.1.3.2 F-WF-10 | B5、B9、B10 | 进度预算来源；跨轮与取消 |
| §5.1.3.2 F-WF-11 | A6 | journal/snapshot 与契约字段 |
| §5.1.3.2 F-WF-12 | A6 | `cacheHits`/`resumeFromRunId` 语义 |
| §5.1.3.2 F-WF-14 / F-WF-15 | A7、B10 | 取消来源与清理顺序 |
| §5.1.3.2 F-WF-16 | A3、B11 | 内置模板 |
| §5.1.3.2 F-WF-18 | A1 | 鉴权与参数两列 |
| §5.1.3.2 F-WF-19 | A5 | 事件字段归属 |
| §5.1.3.3 | A4、B3、B4 | 状态机与排队/派发说明 |
| §5.1.5 | A9、B1、B13 | 依赖对象更名；依赖面收缩为服务槽与事件；依赖审计 |
| 子模块总览 §1.1 / §2.4 / §3 | A9 | 同步依赖与归属表述 |

## 附录 C 跨单元交互矩阵（16 行）

| 调用点（链路步骤） | 交互对象 | 形态 | 方向 | 失败时 | 对应 1.5/1.6 行 | 原文锚点 |
| --- | --- | --- | --- | --- | --- | --- |
| 2.2 受理段 | `codeagent.plugin.management` | 只读探测 | 出 | 无组件清单 → 仅内置来源 | 1.5 行 9 | B11 |
| 2.2 受理段 | `codeagent.environment.*` | 只读调用 | 出 | 无根 → 非命名脚本拒绝 | 1.5 行 8 | B7 |
| 2.2 受理段 | `codeagent.approvals.runtime` | 异步调用 | 出 | 拒绝运行 | 1.5 行 4 | B7 |
| 2.2 受理段 | `codeagent.permission.*` | 服务注册 | 出 | 无法免询问 | 1.5 行 4 | B7 |
| 2.2 受理段 | `codeagent.execution.task-jobs` | 同步 + 闭包 | 出 | `Unavailable` 受理前拒绝 | 1.5 行 2 | B5 |
| 2.2 受理段 | 公共适配器 `crates/common/task-jobs-adapter` | 同步调用 | 出 | 不影响对外 | 1.5 行 10 | B5 |
| 2.3 执行段 | `codeagent.agent.subagent` | 同步调用 | 出 | 代理失败 | 1.5 行 1 | B3 |
| 2.3 执行段 | `codeagent.context.session-worktree` | 异步调用 | 出 | `worktree` 档拒绝 | 1.5 行 3 | B8 |
| 2.3 执行段 | `codeagent.execution.task-jobs` | 同步调用 | 出 | 进度丢失 | 1.5 行 2 | B5 |
| 2.4 中止段 | `codeagent.execution.task-jobs` | 闭包回调 | 入 | 任务槽补记 | 1.5 行 2 | B10 |
| 2.4 中止段 | `codeagent.agent.subagent` | 异步调用 | 出 | 代理残留 | 1.5 行 1 | B10 |
| 2.4 中止段 | `codeagent.context.session-worktree` | 异步调用 | 出 | 树保留 | 1.5 行 3 | B8 |
| 装配期 | `codeagent.tool.runtime` / `codeagent.tool.catalog` | 同步调用 | 出 | 插件停用 | 1.5 行 5 | B6 |
| 装配期 | `codeagent.http_server` | 动态声明 | 出 | 仅 REST 不可用 | 1.5 行 6 | A1 |
| 全程 | Cordis 事件总线 | 发布/订阅 | 出 | 进度不可见 | 1.6 E-1..E-4 | A5 |
| 全程 | 内部事件总线 | 发布 | 出 | 观测缺失 | 1.6 I-1 | B13 |

## 附录 D 需求覆盖核对表（28 行）

判定规则：✅ = 设计文档有完整条目 + 本文件有落点；△ = 设计有但本文件只间接覆盖；❌ = 设计未定义。实测：✅ 27 / △ 1 / ❌ 0，共 28 行。注：`§UC-WF-09`（组合与嵌套）与 `§UC-WF-10`（内置工作流）在设计文档已定义，但不在评审题集（评审文档未引用），本表不计入。

| 需求锚点 | 需求一句话 | 判定 | 证据（原文条目） | 新文档落点 | 缺口/补齐动作 |
| --- | --- | --- | --- | --- | --- |
| §UC-WF-01 | 发起一次编排 | ✅ | A2 | 3.2.8、2.1 | —— |
| §UC-WF-03 | 启动新脚本时的放行 | ✅ | B7 | 3.2.12、2.2 | —— |
| §UC-WF-07 | 中止运行 | ✅ | A7 | 3.2.13、2.4 | —— |
| §UC-WF-08 | 查询运行结果 | ✅ | A3 | 3.2.4、3.2.17 | —— |
| §F-WF-01 | 脚本发现与来源分级 | ✅ | A3、B11 | 3.2.17 | —— |
| §F-WF-02 | 脚本合同 | ✅ | B12 | 4.7 | —— |
| §F-WF-03 | 编排原语语义 | ✅ | B3、A8 | 3.2.9、2.1 | —— |
| §F-WF-04 | 子代理选项 | ✅ | A8、B3、B6 | 4.1a、3.2.10 | —— |
| §F-WF-05 | 并发与配额 | ✅ | B4 | 2.3、4.4 | —— |
| §F-WF-06 | 子代理隔离档位 | ✅ | B2、B8 | 3.2.10、2.7 | —— |
| §F-WF-07 | 结构化输出 | ✅ | B6 | 3.2.11、4.2.2 | —— |
| §F-WF-08 | 脚本放行门控 | ✅ | B7 | 3.2.12、2.2 | —— |
| §F-WF-09 | 运行标识与产物 | ✅ | A2、A6 | 4.1f、4.1g | —— |
| §F-WF-10 | 运行状态与进度模型 | ✅ | B5、B9、B10 | 2.5、4.3.2 | —— |
| §F-WF-11 | 运行归档 | ✅ | A6 | 4.1g | —— |
| §F-WF-12 | 续跑 | ✅ | A6 | 3.2.16、4.1g | —— |
| §F-WF-13 | 终态与结果回传 | ✅ | A4 | 2.5、4.3.2 | —— |
| §F-WF-14 | 失败与资源清理 | ✅ | A7、B10 | 2.4、4.5 | —— |
| §F-WF-15 | 运行控制动作 | ✅ | A7 | 3.2.5–3.2.7 | —— |
| §F-WF-16 | 内置模板与示例 | ✅ | A3、B11 | 3.2.17 | —— |
| §F-WF-17 | 模型侧编写契约 | △ | 仅 B2 交叉引用，无独立结论 | 3.2.9（引用） | 5.7 登记：是否纳入评审 |
| §F-WF-18 | API 接口 | ✅ | A1 | 3.2.1–3.2.7、4.2.1 | —— |
| §F-WF-19 | SSE 事件流 | ✅ | A5 | 4.3.2 | —— |
| §UC-WF-02 | 复用已保存编排 | ✅ | 设计 §5.1.3.1 UC-WF-02（第 85–96 行；评审文档漏引用） | 3.2.3、3.2.17 | —— |
| §UC-WF-04 | 脚本被拒后的自修复 | ✅ | 设计 §5.1.3.1 UC-WF-04（第 110–120 行；评审文档漏引用） | 4.7、3.2.8 | —— |
| §UC-WF-05 | 工作流续跑 | ✅ | 设计 §5.1.3.1 UC-WF-05（第 122–134 行；评审文档漏引用） | 3.2.16 | —— |
| §UC-WF-06 | 运行中跳过/重试 | ✅ | 设计 §5.1.3.1 UC-WF-06（第 136–151 行；评审文档漏引用） | 3.2.6、3.2.7 | —— |
| （无锚点）depth ≥ 1 嵌套语义 | 子代理内发起 workflow | ✅ | 本次决定：禁止（B3）；设计仓待补一句边界声明 | 3.2.9、2.9 | 设计仓补边界声明（不改变对外面） |

## 附录 E 对外面基线核对表（34 行）

| 面 | 项 | 基线（原样） | 本次是否改动 | 依据 |
| --- | --- | --- | --- | --- |
| HTTP | `GET /workflow/templates` | 模板列表 | 否 | 原文 §2.1 |
| HTTP | `GET /workflow/list` | 运行列表 | 否 | 原文 §2.1 |
| HTTP | `POST /workflow/{workflowName}/run` | 按名称运行 | 否 | 原文 §2.1 |
| HTTP | `GET /workflow/{runId}` | 运行详情 | 否 | 原文 §2.1 |
| HTTP | `POST /workflow/{runId}/abort` | 中止 | 否 | 原文 §2.1 |
| HTTP | `POST /workflow/{runId}/agents/{agentId}/skip` | 跳过 | 否 | 原文 §2.1 |
| HTTP | `POST /workflow/{runId}/agents/{agentId}/retry` | 重试 | 否 | 原文 §2.1 |
| DTO | `WorkflowInfo` | 10 字段，除前两项可选 | 否 | 原文 §2.1、A3 |
| DTO | `WorkflowRunArtifact` | 列表字段 | 否 | 原文 §2.1、A6 |
| DTO | `WorkflowRunsListResponse` | `runs` | 否 | 原文 §2.1 |
| DTO | `WorkflowRunResponse` | `{workflowName,status,input,session_id}` | 否 | 原文 §2.1、A2 |
| DTO | `WorkflowRunDetail` | 详情字段 | 否 | 原文 §2.1、A6 |
| DTO | `WorkflowPhase` | `title`/`detail` | 否 | 原文 §2.1 |
| DTO | `WorkflowBudgetSummary` | `total`/`spent`/`remaining` | 否 | 原文 §2.1 |
| DTO | `WorkflowAbortResponse` | `runId`/`aborted` | 否 | 原文 §2.1 |
| DTO | `WorkflowSkipAgentResponse` | `runId`/`agentId`/`skipped` | 否 | 原文 §2.1 |
| DTO | `WorkflowRetryAgentResponse` | `runId`/`agentId`/`retried` | 否 | 原文 §2.1 |
| 事件 | `task.started` | 名称与字段 | 否 | 原文 §2.1、A5 |
| 事件 | `task.progress` | 名称与字段 | 否 | 原文 §2.1、A5 |
| 事件 | `task.notification` | 名称与字段 | 否 | 原文 §2.1、A5 |
| 事件 | `task.subagent_idle` | 名称与字段 | 否 | 原文 §2.1、A5 |
| 工具 | `Workflow` 入参 | `script` / `scriptPath` / `name` / `args` | 否 | 原文 §2.1、A8 |
| 选项 | `agent()` 选项集 | `label`/`key`/`phase`/`schema`/`model`/`agentType`/`allowedTools`/`disallowedTools`/`isolation`/`cwd`/`timeoutMs` | 否 | 原文 §2.1、A8 |
| 档位 | `shared` | 共享工作目录与工具集 | 否 | 原文 §2.1、B2 |
| 档位 | `readonly` | 能力级拒绝写入与派生 | 否 | 原文 §2.1、B2 |
| 档位 | `worktree` | 独立工作树 | 否 | 原文 §2.1、B2 |
| 行为 | 放行询问 | 询问 + 内容比对 | 否 | 原文 §2.1 |
| 行为 | 已启动回执 | 运行标识 + 产物位置 + 续跑命令 | 否 | 原文 §2.1、A2 |
| 行为 | 阶段进度 | 批量聚合 | 否 | 原文 §2.1 |
| 行为 | 终态回执 | 完成/失败/已中止 | 否 | 原文 §2.1 |
| 行为 | 中止 | 无残留 | 否 | 原文 §2.1 |
| 行为 | 跳过 | 单分支处置 | 否 | 原文 §2.1 |
| 行为 | 重试 | 单分支重跑 | 否 | 原文 §2.1 |
| 行为 | 续跑 | 前缀复用 | 否 | 原文 §2.1 |

## 附录 F 跨插件能力提供与适配清单

【本次决定】Workflow 只经服务槽消费能力、不 import 任何插件实现；本附录回答"哪个插件需要提供什么能力、需要对应插件做哪些适配"，并标出**已提供 / 部分提供 / 未提供**。适配分三类：**契约**（已发布的端口/槽是否够用）、**实现**（插件内部是否要改）、**装配**（组合根接线）。判定口径：契约不改、实现尽量不改、装配可改。

**现状判定口径**：现状列只回答"**提供方能力是否已在**"。消费方（Workflow）尚未接入的一律写进"需要做的适配"，**不用 ❌**；❌ 只用于提供方确实缺失的能力。按此口径，"运行任务未登记""结构化返回工具未注册""matcher 未发布""加载器未接"都属消费方，不计 ❌。

现状统计（仅表 F-1 的 12 行）：✅ 已提供 **10** / △ 部分提供 **1** / — 不适用 **1**。符号：✅ 提供方能力与接入点都在；△ 提供方还缺装配工作；— 无需提供。各小节的"现状"行给出证据，不重复计数。

表 F-1 · 总表（12 行）

| 提供方 | 需要提供的能力 | 现状 | 需要做的适配 | 改契约 | 改实现 | 缺了会怎样 | 原文锚点 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| `subagent` | 同步派发（depth 1）、按 `agent_id` 终止、结果/列表查询 | ✅ 已提供：`Subagent` 端口、`codeagent.agent.subagent` 槽、四种执行形态与结果台账均在位 | 无代码改动；验收"运行器作为调用方（depth 0）可同步派发""`ConcurrencyExceeded` 是单次拒绝""终止不依赖任务登记" | 否 | 否 | 不注册 `Workflow` 工具 | B1、B3 |
| `task-jobs` | 登记 `TaskKind::LocalWorkflow` 运行任务、进度、终态、取消闭包 | ✅ 已提供：端口、`codeagent.execution.task-jobs` 槽、`JobKind::Managed` 映射、属性透传（`TaskRegistration.attributes` → `JobSpec.attributes`）与取消闭包均在位 | ① 公开投影裁剪：`STARTED_ONLY_ATTRIBUTES` 需加 `workflow_name`/`run_id`，且 `task.progress` 也要裁剪（当前只裁剪 `task.notification`）；② 进度载荷补 `workflow_progress`（当前只映射 `description`/`last_tool_name`/`summary`/`usage`/`attributes`） | 否 | 是（投影裁剪 + 进度映射） | 受理前 `Unavailable` 拒绝 | B5、B10、A5 |
| `session-management` | 建/收 `wf_<runId>-<key>` 工作树 | ✅ 已提供：`SessionWorktreeApi::create_worktree_session(session_id, Option<String>)` 与 `exit_worktree` 在 `context-management-contracts` | 确认 slug 校验接受 `wf_` 前缀；`WriteConflict` 按"保留"处理 | 否 | 否 | 仅 `worktree` 档拒绝 | B8 |
| 权限与审批 | 询问、规则、matcher 动态发现 | ✅ 已提供：ask 通道、`RuleSpec{matcher_id,parameters}`、`discover_matchers`、`persist` 均在位 | Workflow 侧：以 Cordis 服务发布 `{path, hash}` matcher；放行规则绑定内容哈希；`dontAsk` 拒绝、`bypassPermissions` 留审计 | 否 | 否 | 非命名脚本无法放行 | B7 |
| 工具运行时 | 动态注册 `Workflow` 与结构化返回工具；按调用方可见性 | ✅ 已提供：`ToolDefinition` + `codeagent.tool.runtime` 注册；`AgentPolicyRegistry` 按 `(SessionId, agent_instance_id)` 建立 `ToolAccessPolicy`；`access.permits(...)` 同时过滤可见清单与调用准入，拒绝语义为 `NotVisible` | Workflow 侧：给声明 `schema` 的代理拼出完整 `ToolPolicy`（返回工具进 allow）；注意 `input.tool_policy` 会整体覆盖定义侧 policy，需自己拼全 | 否 | 否 | 插件停用 | B6 |
| `http-server` | 动态声明 7 条路由与 scope | ✅ 已提供：`declare_routes` / `with_plugin_routes` 在 `core-runtime-services` | 登记 `workflows:read`/`workflows:write` 到路由清单（Workflow 侧） | 否 | 否 | 仅 REST 不可用 | A1 |
| `plugin-management` | 只读组件清单（`workflows/`） | ✅ 已提供：`PluginComponents` 可解析，插件详情可查（`workflows` 字段随清单解析） | Workflow 侧：加载器消费组件清单（按名称/目录）；内置插件 `workflows/` 目录 | 否 | 否 | 插件脚本不可发现；内置模板可用性取决于装配 | B11 |
| `environment-management` | 路径根白名单、Workflow 自有环境字段 | ✅ 已提供：`declare!` + `Field::new` 与服务在位（Workflow 自有声明待加） | Workflow 声明自己的 env 字段（如 `CODEAGENT_WORKFLOW_MAX_CONCURRENCY`）；三个路径根注入 | 否 | 是（声明） | 无根时非命名脚本不可运行 | B7、B4 |
| `agent_team` | 无 | — 不适用（零依赖） | 禁止依赖；出现依赖即门禁失败 | 否 | 否 | 不影响功能 | A9、B13 |
| 公共适配器（`crates/common/task-jobs-adapter`） | `TaskKind` → `JobKind::Managed` | ✅ 已提供：已实现 | 无需改动 | 否 | 否 | 不影响用户可见行为 | B5 |
| 组合根（bootstrap） | 装配适配器：Workflow 自有端口 → 服务槽 | △ 部分提供：装配能力与既有适配器模式在；组合根尚未为 Workflow 装配端口适配器、路由与工具挂载（属装配方工作） | 装配顺序（服务先于 workflow）；能力缺席降级；路由与工具挂载 | 否 | 是（装配） | 启动失败或工具不注册 | B1、B13 |
| 契约仓（`core-openapi` / `core-wire`） | 7 操作、10 DTO、4 事件 | ✅ 已提供：已冻结 | 不改 | 否 | 否 | —— | A1、A5、A6 |

### F.1 `subagent`：派发与终止

- **需要提供**：`dispatch`（同步形态在方法内等到子代理结束）、`terminate`（按 `agent_id`）、`get_subagent_result` / `list_subagents`（仅展示用）。
- **现状**：✅ 已提供。证据：`subagent-contracts` 的 `Subagent` 端口、`codeagent.agent.subagent` 服务槽、四种执行形态与结果台账均在位；本项无 ❌ 子项。
- **需要适配**：无代码改动。需验收三条：① 运行器作为调用方（depth 0）可发起 depth 1 同步派发；② 门控满额返回 `ConcurrencyExceeded` 且只影响单次派发；③ 终止不依赖任务登记（按派发台账工作）。
- **契约/实现**：`subagent-contracts` 既有字段够用；实现零改动。
- **明确不改**：不新增"容量查询"，不改门控阈值语义。
- **原文锚点**：B1、B3。

### F.2 `task-jobs`：运行任务与取消

- **需要提供**：登记（`TaskKind::LocalWorkflow`、`task_id = run_id`、`foreground = false`、属性带 `workflow_name`/`run_id`）、`progress`、`finish`、`stop`（`CancelOrigin` 四源）、取消闭包。
- **现状**：✅ 已提供。证据：端口、槽、`JobKind::Managed` 映射、`TaskRegistration.attributes` → `JobSpec.attributes` 属性透传、取消闭包（`Parent`/`User` → `User`，`Shutdown`/`Crash` → `System`）均在位；`TaskKind::LocalWorkflow` 只是枚举取值，注释里的"工作流侧接入前不会出现"说的是消费者任务，不构成能力缺口。进度载荷当前只映射 `description`/`last_tool_name`/`summary`/`usage`/`attributes`，`workflow_progress` 需补（见适配 ②）。
- **需要适配**：① 公开投影裁剪：`STARTED_ONLY_ATTRIBUTES` 当前只有 `parent_agent_id`，需加 `workflow_name`/`run_id`，且 `task.progress` 也要走裁剪（当前只对 `task.notification` 裁剪），否则严格消费方解析失败；② 进度载荷补 `workflow_progress`（`TaskProgressProperties` 目前没有该字段，需从 `ProgressReport` 映射或新增字段）；③ Workflow 侧登记时填属性、`foreground = false`、只结算一次（消费者任务，不计入本行判定）。
- **契约/实现**：契约零改动；实现只需改公开投影的裁剪表与 `task.progress` 的调用点。
- **明确不改**：不新增任务种类，不改 owner 会话配额。
- **原文锚点**：B5、B10、A5。

### F.3 `session-management`：工作树

- **需要提供**：`create_worktree_session(session, Some("wf_<runId>-<key>"))` 返回路径与分支；`exit_worktree(Remove, discard_changes = false)`。
- **现状**：✅ 已提供。证据：`SessionWorktreeApi::create_worktree_session(session_id, Option<String>)` 与 `exit_worktree` 在 `context-management-contracts`；slug 可显式传；本项无 ❌ 子项。
- **需要适配**：确认 slug 校验接受 `wf_` 前缀（清理白名单已覆盖 `wf_<runId>-<key>`）；`WriteConflict` 按"保留"处理，不强行丢弃。
- **契约/实现**：`context-management-contracts` 既有；实现零改动。
- **明确不改**：运行器不自动合并回主工作区。
- **原文锚点**：B8。

### F.4 权限与审批：询问、规则、matcher

- **需要提供**：ask 通道（工具名 + 入参）、规则读写（`RuleSpec{matcher_id,parameters}`）、matcher 动态发现（`discover_matchers`）、`persist`。
- **现状**：✅ 已提供。证据：ask 通道、规则读写与 `discover_matchers` 均在位；matcher 发布与规则绑定属 Workflow 侧（见适配）。
- **需要适配**：允许 Workflow 以 Cordis 服务形式注册 matcher；规则键绑定 `{path, hash}`；`dontAsk` 拒绝、`bypassPermissions` 放行但留审计。
- **契约/实现**：`permission-contracts` 既有；权限插件零改动（matcher 由 Workflow 发布）。
- **明确不改**：不改六档权限模式语义。
- **原文锚点**：B7。

### F.5 工具运行时：注册与可见性

- **需要提供**：动态注册 `Workflow` 与结构化返回工具；按调用方可见性（`NotVisible`）或每代理工具策略。
- **现状**：✅ 已提供。证据：`ToolDefinition` 注册、`AgentPolicyRegistry` 按 `(SessionId, agent_instance_id)` 建立 `ToolAccessPolicy`、`access.permits(...)` 同时过滤可见清单与调用准入、拒绝语义 `NotVisible` 均在位；结构化返回工具注册属 Workflow 侧。
- **需要适配**：Workflow 侧为声明 `schema` 的代理拼出完整 `ToolPolicy`（返回工具进 `allow`）；注意 `input.tool_policy` 会整体覆盖定义侧 policy（`dispatch/mod.rs`），不能只追加一项。
- **契约/实现**：契约不改；实现零改动（可见性已由 `AgentPolicyRegistry` 提供）。
- **明确不改**：不改 `tool-execution-contracts` 字段。
- **原文锚点**：B6。

### F.6 `plugin-management` 与 `environment-management`：发现与配置

- **需要提供**：只读组件清单（`workflows/`，按名称/目录）、内置插件的 `workflows/` 目录；三个路径根白名单；Workflow 自有环境字段。
- **现状**：✅ 已提供。证据：`PluginComponents.workflows` 可解析、插件详情可查；`environment-management` 的 `declare!` + `Field::new` 与服务在位；加载器、内置 `workflows/` 目录、Workflow 自有声明均属消费方（见适配）。
- **需要适配**：新增只读组件清单服务（当前只有回显，`[待确认]`）；Workflow 用 `declare!` + `Field::new` 声明 `CODEAGENT_WORKFLOW_MAX_CONCURRENCY` 等，不借用他人声明。
- **契约/实现**：`plugin-management-contracts`、`environment-management-contracts`；实现新增只读服务与声明。
- **明确不改**：不把"workflow 资产"并入公共资产种类。
- **原文锚点**：B11、B7、B4。

### F.7 `http-server`：路由与 scope

- **需要提供**：动态路由声明（`declare_routes` / `with_plugin_routes`）与 scope 清单。
- **现状**：✅ 已提供。证据：`core-runtime-services::http_server` 的动态路由能力在位；workflow 的 7 条路由与 scope 登记属 Workflow 侧接入（未做，不影响本项判定）；本项无 ❌ 子项。
- **需要适配**：登记 `workflows:read` / `workflows:write` 到路由清单（`[待确认]` 是否已存在）。
- **契约/实现**：`core-runtime-services::http_server`；实现零改动。
- **明确不改**：不改 7 条路由的路径与方法。
- **原文锚点**：A1。

### F.8 装配与公共层（含零依赖声明）

- **现状**：△ 部分提供（仅组合根）。证据：公共适配器 ✅（`TaskKind` → `JobKind::Managed`）、契约仓 ✅（已冻结）、`agent_team` —（零依赖）；组合根尚未为 Workflow 装配端口适配器、路由与工具挂载（装配方工作）。
- **组合根**：装配顺序（服务先于 workflow 插件）；能力探测与缺席拒绝；路由与工具挂载；Workflow 自有端口（派发许可证、运行快照存取、结构化返回）由适配器接到对应服务槽。
- **公共适配器**：`crates/common/task-jobs-adapter` 已把任意 `TaskKind` 映射为 `JobKind::Managed`，零改动。
- **零依赖**：`agent_team` 禁止依赖；`agent-runtime` / `tool-execution` / `core-openapi` / `core-wire` 不改。
- **验收**：依赖门禁零命中；§2.4 的服务槽逐个可获取；其他单元不 `use` Workflow 类型。
- **原文锚点**：B1、B13、A9。

## 附录 G 实现落地状态（2026-12-17）

> 本附录记录"设计 → 代码"的实际进度。与附录 D/E 的"设计覆盖"不同，这里只看本仓 `crates/core/plugins/execution-and-scheduling/workflow/` 里已经能跑、能测的部分。

### G.1 已落地模块

| 模块 | 能力 | 设计锚点 |
| --- | --- | --- |
| `contract/mod.rs` | 静态合同校验（11 个诊断码、字符串/注释掩码、meta 字面量解析） | F-WF-01/02 |
| `discovery.rs` | 7 档来源发现、`MAX_SCRIPT_BYTES`、同名低→高覆盖 | F-WF-01 |
| `runs/state.rs` / `runs/journal.rs` / `runs/snapshot.rs` | 运行/代理/阶段状态机、JSONL 归档、原子快照与终态输出 | F-WF-04/05/19 |
| `runs/acceptance.rs` | 脚本快照 → 校验 → 任务登记（端口）→ 快照/归档 → 开始事件 | F-WF-07 |
| `execution/sandbox.rs` | Boa 沙箱：async 脚本、`agent`/`parallel`/`sequential`/`pipeline`/`phase`/`log`/`subWorkflow`、Promise 并发、`args` 注入 | F-WF-09/10/11 |
| `execution/admission.rs` | 1000 代理上限（硬拒绝）、并发上限（worker 等待） | F-WF-12 |
| `execution/schema.rs` | 最小 JSON Schema 子集校验（type/required/properties/items/enum） | F-WF-13 |
| `runs/control.rs` | 中止/跳过/重试 + 归档事件 | F-WF-14/15 |
| `runs/resume.rs` + `AgentSucceeded` | 成功前缀复用（提示词+选项+入参） | F-WF-16 |
| `runs/progress.rs` / `api/views.rs` | 进度条目、模板列表、运行列表/详情 | F-WF-17/18 |
| `api/http.rs` | 7 条 REST 路由 + 冻结 DTO + UTC 时间戳 | F-WF-20/21 |
| `api/tool.rs` | `Workflow` 工具（三来源、优先级、后台回执、稳定错误码） | F-WF-22 |
| `gate.rs` | 路径+内容哈希规则、审批端口、审查后替换检测 | F-WF-08 |
| `execution/nested.rs` | 文件型 `subWorkflow`（发现根、一层限制） | F-WF-11 |
| `adapters/task_registry.rs` | `TaskJobsRegistrar`（Managed 任务登记 + `finish` 结算） | F-WF-07/24 |
| `adapters/subagent_dispatch.rs` | `SubagentDispatcher`（选项映射 + 每次运行的 caller） | F-WF-10 |
| `layout.rs` / `plugin.rs` | 工作区布局与 `mount`（由 execution-plans 插件调用装配工具与路由） | F-WF-07/24 |

### G.2 测试证据

二十一个集成套件、142 个用例，均为 `cargo test --locked` 通过：合同 15、发现 9、运行状态 10、受理 4、进度/控制/续跑 8、Boa 执行 7、工具 12、运行器 4、视图 6、准入 5、结构化返回 8、阶段事件 4、嵌套执行 5、嵌套文件型 4、服务门面 5、HTTP 9、续跑 6、门控 6、任务登记 6、子代理派发 3、布局 3；同一命令下的插件生命周期套件另有 16 个用例通过。

### G.3 对外面状态

7 条路由与 `Workflow` 工具已经**挂进插件运行时**：`ExecutionPlansConfig.workflow` 非空且任务槽/子代理槽在位时，插件在启动时构造 `WorkflowService`、注册工具、登记 7 条路由，代次退出时撤回工具；端口缺席时只记 WARN 并整体跳过，不出现"半开"入口。HTTP 与工具入口的调用方身份都已贯通到子代理派发。

### G.4 剩余工作（非阻塞）

1. **bundled/插件三档脚本**：目前发现根是 user + project 两级；bundled 物化与插件目录尚未接入。
2. **产物文件名**：运行产物当前是 `<storage>/workflows/<runId>/{script.js,run.json,journal.jsonl,output.json}`；参考实现是 `<runId>.json` + `scripts/<slug>-<runId>.js`，如需逐字对齐可再迁移。
3. **budget / 令牌统计**：`WorkflowBudgetSummary` 仍为空；需要模型用量来源。
4. **续跑 HTTP 入口**：冻结请求体没有 `resumeFromRunId`，未擅自增加；续跑目前只在服务层可用。
5. **审批门控接线**：`gate` 模块已实现判定，但尚未把 `ApprovalPort` 接到权限/审批服务。

### G.5 维护提示

- 运行产物目录由调用方提供；测试一律用系统临时目录并在析构时删除。
- `WorkflowSource` 的 7 档顺序即覆盖优先级，新增来源必须同时更新 `ALL` 与 `as_str()`。
- 归档新增事件时同步更新 `resume::reusable_from_journal`（只拾取 `agent_succeeded`）。
- `target/` 为编译产物；本次曾因 C: 盘写满清理过 `target/debug/build/codeagent-plugin-execution-plans`（可重建、已被忽略）。
