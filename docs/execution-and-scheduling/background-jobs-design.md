# 后台任务插件详细设计

> Rust 风格架构设计 · 独立 L2 `task_jobs`（任务注册表）+ 工具域 L2 `tool_task`（模型面任务工具）· 进程内运行 · 评审稿
>
> 规格正本：`CodeAgentDesign/system_spec/内核/执行与调度/Task/系统设计-内核-执行与调度-Task子模块设计.md`（生命周期与接口语义）、`…/工具与扩展-Tool/执行编排-判活与后台化.md`（判活、后台化、终止）、`…/内置工具-任务与后台.md`（TaskOutput/TaskStop）。接口出入参以规格为准；`deepseek-harness` 的 `jobs` 领域与 `codex-rs` 的 `unified_exec` 只作为架构与实现参考，两者与规格冲突时不采纳。

## 1. 定位

后台任务插件为长耗时工作提供脱离当前对话轮次继续运行的能力：命令、子代理、团队成员、工作流、超时后台化的 MCP 工具和归纳任务在转入后台时登记到一个进程内注册表，由注册表统一持有状态、输出文件、终止入口、事件和并发门控；模型通过 `TaskOutput` / `TaskStop` 读取与停止，终端与 SDK 通过 `task.*` 事件观察。

插件不做的事：不决定何时转后台（由触发方自判）、不执行任务本身（执行资源归各生产方）、不向模型注入通知（只发事件，由 Agent 循环订阅投递）、不恢复执行（崩溃后只重建可读记录，重跑必须经模型重新发起工具调用）。

### 1.1 规格裁决

设计仓内对后台任务的归属有三种说法，本设计按下表裁决。裁决依据是设计仓 `arch_spec/4+1视图/CodeAgent-logical-view.md` 的职责表与 `CodeAgent-code-view.md` §迁移原则，它们是架构层的权威；工具域的《后台任务插件》详设和 Agent 协同总览是模块层文档，与架构层冲突时以架构层为准。

| 事项 | 规格中的说法 | 裁决 | 影响 |
|---|---|---|---|
| 注册表归属 | 工具域详设：独立 crate `agent-plugins-tool-jobs`；Agent 协同总览：ToolExecutor 内部子模块；逻辑视图：`execution_and_scheduling.background_jobs` | **独立 L2 `task_jobs`**（`crates/core/plugins/task-jobs/`），不占业务域；契约 `task-jobs-contracts` 进契约仓 | `background_jobs` 只保留进程内协作任务宿主与后台服务生命周期管理；注册表与会话同生命周期，按 DSH 的约定、实现、消费者分层独立演进 |
| 模型面工具归属 | 工具契约与装配：TaskOutput/TaskStop 恒注册常开，归 3.6 任务与后台 | **独立 L2 `tool_task`**（`crates/core/plugins/tools-and-extensions/tool-task/`），归工具域；只依赖 `task-jobs-contracts` 的 `TaskJobs` 端口，自行向工具运行时登记 | 与 dsh 的 `dsh-tool-jobs` 同构：注册表实现不依赖工具契约，工具不依赖注册表实现；工具的 schema 与权限走工具运行时统一管线 |
| 输出存储 | 规格单任务输出文件，5GB 上限；DSH 为有界内存环 | **输出文件为唯一事实源**，注册表只持路径与偏移，不搬运字节 | 5GB 输出不能进内存；观察者与模型读同一文件 |
| 停止中间态 | 规格状态集无 `stopping`；DSH 有 `stopping` | **不新增对外状态**；终止请求到进程实际退出之间记为内部 `Stopping`，对外仍投影 `running`，`read` 的 `status` 同样返回 `running` | TUI 状态词汇不变；内部态只用于幂等与并发计数 |
| 前台占用 | UC-TK-01：前台超阈值提示可后台化，同一进程只对应一个任务编号 | **注册表增加 `Foreground` 登记**：命令启动时即登记，编号在后台化时沿用 | 支持 Ctrl+B 原地转后台不重建进程；对模型不可见，`TaskOutput` 对前台任务返回 `not_ready` |

### 1.2 与 DSH、Codex 的取舍

| 参考来源 | 采纳 | 不采纳及原因 |
|---|---|---|
| DSH `dsh-jobs` | 契约与实现分离；按 owner 鉴权；结算首次优先；`awaited` 标记避免重复通知；`remove` 只针对调用方自行收走的终态记录；启动前准入、启动后注册不可失败 | 有界内存环（规格是文件）；`stopping` 对外状态（规格状态集固定）；无 owner 的任务（规格所有任务归属会话） |
| DSH `dsh-tool-jobs` | 模型先读则撤回待投递通知；模型自己 `kill` 的结算不再通知；等待因用户输入让位；同批多个完成只占一步 | 唤醒空闲会话的 `followup` 链路与 `maxConsecutiveWakes`（归 Agent 循环的续跑策略，本插件只发事件） |
| Codex `unified_exec` | 统一进程表；`initial_exec_command_active` 区分首调与后台轮询；退出后等待输出排干再发终态事件；Windows 首次等待下限 10s；LRU 清理已退出的会话 | `write_stdin` 交互式轮询接口（规格的读取入口是 TaskOutput）；PTY 持久终端（规格不要求） |

## 2. 架构

### 2.1 组件关系

```mermaid
flowchart LR
    subgraph Producers["生产方（调用 start）"]
        SH["命令执行<br/>tool-shell"]
        AG["子代理 / 团队 / 工作流<br/>agent-coordination"]
        MCP["MCP 工具<br/>后台化衔接"]
        MEM["归纳任务<br/>context-management"]
    end
    subgraph BJ["task_jobs 插件（根级）"]
        REG["JobRegistry<br/>登记表 · 状态机 · 门控"]
        OBS["观察哨<br/>判活 · 疑似等待输入 · 容量"]
        OUT["输出文件<br/>按会话隔离 · 5GB"]
        ARCH["运行归档<br/>恢复候选"]
    end
    subgraph Tools["tool_task 插件（工具域）"]
        TO["TaskOutput"]
        TS["TaskStop"]
    end
    LOOP["Agent 循环<br/>agent_runtime"]
    TUI["终端 / SDK"]
    HTTP["HTTP 路由"]

    SH & AG & MCP & MEM -->|"start / append / report_progress / finish"| REG
    REG --> OUT
    REG --> ARCH
    REG -.-> OBS
    OBS -.-> OUT
    TO & TS -->|"read / stop / list"| REG
    HTTP -->|"task.cancel → stop<br/>recovery → 恢复"| REG
    REG -->|"task.* 事件"| TUI
    REG -->|"task.notification"| LOOP
    LOOP -.->|"工具调用（权限同链）"| TO
```

生产方只依赖 `task-jobs-contracts` 中的 `TaskJobs` 端口；注册表不依赖任何生产方、工具或 Agent 循环。Agent 循环订阅事件契约，不持有注册表引用。

### 2.2 模块划分

```text
crates/core/plugins/task-jobs/            # 根级 L2：任务注册表
  src/plugin/jobs/
    mod.rs                    # 模块组织与重导出
    registry.rs               # 登记表、状态迁移、结算
    output.rs                 # 输出文件创建、追加、分页读取、容量守卫
    archive.rs                # 运行归档、恢复候选
    events.rs                 # task.* 事件类型与插件入口
    record.rs                 # TaskJobsService 与任务记录
  src/plugin.rs               # 服务发布与代次控制

crates/core/plugins/tools-and-extensions/tool-task/   # 工具域 L2：模型面任务工具
  src/tools.rs                # TaskOutput / TaskStop 的定义与执行体
  src/plugin.rs               # TaskToolService 发布与工具运行时登记
```

契约 `task-jobs-contracts` 在契约仓 CodeAgentContracts：根模块放领域端口（`TaskJobs` trait 与载荷类型）。它与既有 `background-jobs-contracts`（`JobSpawner`、`SchedulerService` 等协作任务与调度器槽）并存，互不合并。

### 2.3 生命周期与所有权

- 登记记录的生命周期长于生产方插件和工具组插件：生产方热重载或工具组卸载不停止任务。
- 任务归属发起它的会话。会话释放时，注册表终止该会话全部存活任务、等待结算并移除记录。契约没有记录移除事件，界面需要靠下一次列表刷新收敛（见 §9）。
- 插件代次关停时对所有存活任务执行同样的终止与等待；终止回调抛错时把记录强制置为 `Failed` 并记日志，保证关停不死锁。
- 注册表不持有输出内容，输出文件由会话目录管理方按会话清理；注册表在任务淘汰时删除自己创建的输出文件。

## 3. 状态模型

### 3.1 状态集

```mermaid
stateDiagram-v2
    [*] --> Foreground: 前台启动登记（命令）
    [*] --> Running: 显式后台 / 派发型 / 自动后台化
    Foreground --> Running: 后台化（沿用编号）
    Foreground --> [*]: 前台完成（不通知，移除登记）
    Foreground --> Terminated: 前台取消
    Running --> Stalled: 30 分钟无真实活动（非 PureWait）
    Stalled --> Running: 真实活动
    Running --> Stopping: 终止请求已受理
    Stalled --> Stopping: 终止请求已受理
    Running --> Completed: 正常结束
    Running --> Failed: 异常结束
    Stopping --> Terminated: 进程已退出且输出已排干
    Completed --> [*]
    Failed --> [*]
    Terminated --> [*]
```

| 状态 | 对外投影 | 含义 |
|---|---|---|
| `Foreground` | 不可见 | 命令前台运行中，已登记以便 Ctrl+B 原地转后台；不进入任务列表，不发事件 |
| `Running` | `running` | 后台执行中 |
| `Stalled` | `stalled` | 长时间无真实活动，可回落；非终态，`read` 阻塞等待视为未终态 |
| `Stopping` | `running` | 终止已请求，等待进程退出与输出排干；对模型与界面不暴露，避免与"运行中"产生两套停止词汇 |
| `Completed` / `Failed` / `Terminated` | 同名小写 | 终态，不再迁移 |

`Stalled` 任务自然结束时先回落 `Running` 再收敛终态，与规格的状态图一致。`Stopping` 期间再次 `stop` 返回当前状态，不重复发终止信号。

### 3.2 四个语义标记

四个标记各管一件事，不可互相推导。前两个映射到 `task.notification` 的契约字段，后两个只在注册表内部使用：

| 标记 | 含义 | 使用方 |
|---|---|---|
| `is_user_cancel` | 由用户或外部接口发起终止；系统级联清理为 false | 发布为 `cancelled`；界面决定是否把终止通知入队展示 |
| `is_foreground_sync` | 同步前台完成，结果已通过工具结果返回 | 发布为 `foreground`；Agent 循环据此跳过该条通知的续跑 |
| `counts_as_subagent` | 参与并发计数；同步前台子代理为 false | 注册时递增、结算时递减，归零发 `task.subagent_idle` |
| `is_recover` | 本次注册是恢复重建，复用原编号 | 契约无对应字段，仅用于注册表内部去重 |

## 4. 数据模型

```rust
pub struct JobId(Arc<str>);                       // 类型前缀 + 16 位随机十六进制，URL 安全

pub struct JobSpec {
    pub kind: JobKind,                            // 生产方声明；注册表不枚举
    pub label: String,                            // 展示名：命令文本或任务标题
    pub owner: SessionId,                         // 归属会话，鉴权与清理的键
    pub parent_session_id: Option<SessionId>,     // 父会话，事件双路路由
    pub owning_turn: PromptTurnId,                // 回退截断的抑制判定
    pub liveness: Liveness,                       // ActivityObserved | PureWait
    pub termination: Termination,                 // 进程树 | cancel 闭包 | 不支持
    pub counts_as_subagent: bool,
    pub tool_call: Option<ToolCallRef>,           // 创建该任务的工具调用
    pub output_limit: u64,                        // 单任务输出上限，默认 5GB
    pub output: OutputMode,                       // 重定向直写 | 由生产方追加 | 无输出
    pub cancel: Option<CancelFn>,                 // 同步取消；CancelClosure 时必填，注册表不解释原因
}

pub enum Termination { ProcessTree, CancelClosure, Unsupported }

pub enum OutputMode {
    Redirect { start: Box<dyn FnOnce(SpawnTarget) -> io::Result<ProcessHandle> + Send> },
    Append,
    None,
}

pub struct SpawnTarget {
    pub output_path: PathBuf,                     // 注册表预创建的输出文件
    pub signal: Signal,                           // 任务取消信号，启动闭包融合调用方取消与期限
}

pub struct JobRecord {                            // 注册表私有，永不整体对外
    id: JobId, spec: JobSpec, status: JobStatus,
    notified: AtomicBool,                         // 防重 CAS
    cancel_requested: AtomicBool,
    suppress: EnumSet<SuppressMark>,              // Rewind | SessionExit | CancelRace
    output: OutputState,                          // 路径、已写偏移、截断标志、写句柄
    observe: Option<ObserveState>,                // PureWait 不建
    started_at: DateTime<Utc>, finished_at: Option<DateTime<Utc>>,
    settled: Shared<oneshot::Receiver<()>>,       // 结算提交后关闭
}
```

`JobSpec.termination` 是生产方对"如何停止"的显式声明，注册表按它在 `terminate.rs` 中多态分发，不按 `kind` 名字猜测：`ProcessTree` 由注册表经底座 `SubprocessExecutor` 终止进程树；`CancelClosure` 由注册表调用 `cancel` 向驱动方传递终止意图；`Unsupported` 的 `stop` 返回 `UnsupportedType`。

### 4.1 输出文件

- 路径：`<会话目录>/tasks/<job_id>.log`，注册时创建空文件，追加写，不跟随符号链接。
- 重定向模式由启动闭包把子进程 stdout/stderr 合并后直接写入该文件，注册表不搬运字节。
- 追加模式由生产方经 `append(id, chunk)` 写入；写入前检查容量，超限后写一条截断提示并置 `truncated`，进程类任务同时被容量守卫终止。
- 读取按字节偏移分页，单次上限 8MB；`TaskOutput` 从开头读，界面按 `output_file` 直读文件时默认取尾部。

### 4.2 登记表

进程内单表 `HashMap<JobId, Arc<JobRecord>>` 加每会话索引 `HashMap<SessionId, HashSet<JobId>>`，全部由一把异步互斥锁保护。登记、状态迁移、门控计数在同一临界区内完成，保证并发上限检查与登记原子。没有运行中任务时表为空，观察哨不启动。

## 5. 关键流程

### 5.1 登记与后台化

```mermaid
flowchart TD
    A["生产方调用 start(spec)"] --> B{"预检"}
    B -->|"owner 会话不存活"| R1["Err OwnerNotLive<br/>无登记、无资源"]
    B -->|"kind / label 非法"| R2["Err InvalidSpec"]
    B -->|"该会话存活任务数已达上限"| R3["Err QuotaExceeded<br/>提示先停止不用的任务"]
    B -->|"通过"| C["分配 JobId（冲突重试）"]
    C --> D["创建输出文件"]
    D -->|"失败"| R4["Err OutputUnavailable<br/>无登记"]
    D --> E["调用 start 闭包（重定向模式）<br/>或登记追加模式"]
    E -->|"失败"| F["删除输出文件，无登记"]
    E -->|"成功"| G["提交登记：写入记录<br/>状态 Running（显式后台）或 Foreground（前台启动）<br/>仅 Running 发 task.started"]
    G --> H["注册表接管：<br/>驱动结算 future，启动观察哨"]
    H --> I["返回 JobId"]
```

准入在启动之前完成，启动之后注册不可失败：`start` 返回即表示记录已提交、事件已发。这与 DSH 的"preflight rejection leaves no job id or execution resource"一致，避免生产方拿到一个无法读取或停止的编号。

命令的三类入口在注册表看来是同一条路径：显式 `run_in_background` 直接 `start` 为 `Running`；前台启动时 `start` 为 `Foreground`，Ctrl+B 或超时到达时调 `promote(id)` 沿用编号转 `Running`。MCP 工具前台等待 120s 后由工具运行时的后台化衔接调用 `start`。

`Foreground` 记录不进入任务列表，不发事件，`TaskOutput` 对它返回 `not_ready`。前台任务完成时 `finish` 直接移除登记、不发事件，生产方按同步结果返回。

### 5.2 完成与通知

```mermaid
sequenceDiagram
    autonumber
    participant P as 生产方
    participant R as JobRegistry
    participant O as 输出文件
    participant L as Agent 循环
    participant T as 终端 / SDK

    P->>R: start(spec)
    R-->>P: JobId
    R->>T: task.started
    loop 运行期（Agent 循环不被打扰）
        R->>O: 观察哨 stat 大小
        R->>R: report_progress 计入活动证据
        R->>T: task.progress
    end
    P->>R: finish(id, Completed, summary)
    R->>R: notified CAS（已结算则早退）
    R->>R: 排干输出、写运行归档
    alt 抑制标记命中（回退截断 / 会话退出 / 取消竞态）
        R->>R: 仅记录，不发通知
    else 正常
        R->>T: task.notification（四标记 + summary + 输出路径）
        R->>L: task.notification
        L->>L: is_foreground_sync 过滤后入队
    end
    R->>R: 计数递减，归零补发 task.subagent_idle
```

结算首次优先：第一个到达的终态结果写入记录、关闭 `settled`、释放等待方，然后只投递一轮事件。迟到的生产方结果直接丢弃。

三路抑制是硬承诺，命中任一标记时晚到的结果不入队、不通知，仅记录：

| 标记 | 触发 | 处理 |
|---|---|---|
| `Rewind` | 任务所属 Turn 被回退截断 | 结算时置位；通知不发 |
| `SessionExit` | 会话退出清理时任务仍在运行 | 终止并置位；通知不发 |
| `CancelRace` | 用户取消后任务才完成 | 终止流程预置 `notified`；完成结果按取消处理，补发 `Terminated` |

完成竞态（后台化已触发但调用恰好完成）：工具运行时在转后台前先对任务置 `notified`、剥离结果中的后台编号并重建输出路径。注册表侧对应规则是 `finish` 在 `Foreground` 状态被调用时视为前台完成，直接移除登记、不发事件，生产方按同步结果返回。

### 5.3 停止

```mermaid
flowchart TD
    S["stop(id, cause)"] --> V{"记录存在？"}
    V -->|"否"| N["Err NotFound"]
    V -->|"是"| T{"当前状态"}
    T -->|"终态"| I["幂等返回当前终态<br/>StopResult"]
    T -->|"Stopping"| I2["返回 running，不重复发信号"]
    T -->|"Foreground"| I3["终止进程并移除登记<br/>不发事件"]
    T -->|"Running / Stalled"| D{"终止声明"}
    D -->|"进程类"| K["SIGTERM → 5s → SIGKILL<br/>Windows taskkill /T /F<br/>进程树递归失败回退直接终止"]
    D -->|"代理类"| C["调用 spec.cancel(cause)<br/>驱动方负责真正停止"]
    D -->|"无终止实现"| U["Err UnsupportedType"]
    K --> W["等待进程退出 + 输出排干"]
    C --> W2["等待驱动方 finish 或超时"]
    W --> F["结算 Terminated<br/>is_user_cancel 按调用来源"]
    W2 --> F
    F --> E["task.notification(status=Terminated)<br/>抑制退出码 137 的重复通知"]
```

单任务停止与会话结束批量终止是两套宽限：单任务 5s，会话结束 1s（适配优雅关停 2s 总窗口）。终止前预置 `notified`，进程以 137 退出时不再产生第二条完成通知。

### 5.4 读取

`TaskOutput(task_id, block?, timeout?)` 默认阻塞，100ms 轮询直至三终态或超时（默认 30s，上限 600s）。`Stalled` 算未终态，超时返回 `timeout` 状态且不置 `notified`。非阻塞读：终态则置 `notified` 并返回输出，否则返回 `not_ready`。

输出格式化默认 32K、硬上限 160K，截断保尾部并附全文路径。读取不改变任务状态。

## 6. 接口

### 6.1 领域端口

```rust
#[async_trait]
pub trait BackgroundJobs: Send + Sync + 'static {
    async fn start(&self, spec: JobSpec) -> Result<JobId, JobsError>;
    async fn promote(&self, id: &JobId) -> Result<(), JobsError>;            // Foreground → Running
    async fn append(&self, id: &JobId, chunk: Bytes) -> Result<u64, JobsError>;
    async fn report_progress(&self, id: &JobId, progress: ProgressReport);
    async fn finish(&self, id: &JobId, status: Terminal, summary: Option<String>);
    async fn read(&self, id: &JobId, opts: ReadOptions) -> Result<ReadResult, JobsError>;
    async fn stop(&self, id: &JobId, cause: Option<StopCause>) -> Result<StopResult, JobsError>;
    async fn list(&self, owner: &SessionId) -> Vec<JobView>;
    async fn list_recovery_candidates(&self, owner: &SessionId) -> Result<Vec<RecoveryCandidate>, JobsError>;
    async fn execute_recovery(&self, owner: &SessionId, ids: Vec<JobId>) -> Result<RecoveryReport, JobsError>;
}
```

`reserve_slot` / `release_slot` / `cleanup_session` 不进入端口：并发上限在 `start` 内原子检查，清理由会话生命周期触发注册表内部方法，不暴露给派发方。

| 错误 | 触发 | 对外表现 |
|---|---|---|
| `NotFound` | 编号不存在 | 找不到 |
| `InvalidSpec` | kind/label 为空、上限非法 | 拒绝登记 |
| `QuotaExceeded` | 会话存活任务达到上限 | 提示等待或停止其他任务 |
| `OwnerNotLive` | 归属会话不存活 | 拒绝登记 |
| `OutputUnavailable` | 输出文件创建失败 | 拒绝登记 |
| `UnsupportedType` | 该任务无终止实现 | 拒绝终止 |
| `NotReady` | 非阻塞读且未终态 | `not_ready` |

### 6.2 模型面工具

| 工具 | 入参 | 出参 | 行为 |
|---|---|---|---|
| `TaskOutput` | `task_id`（必填）、`block`（默认 true）、`timeout`（毫秒，默认 30000，上限 600000） | 任务输出 + 状态行 | 阻塞等待或非阻塞读；旧别名 `AgentOutput` / `BashOutput`，旧参数 `agentId` / `bash_id` / `shell_id` 归一化为 `task_id` |
| `TaskStop` | `task_id`（必填） | 停止确认 | 幂等停止；旧别名 `KillShell`；缺 ID 或任务不存在返回结构化错误码 1，非运行中返回 3 |

两工具恒注册恒启用，不随任务双轨开关变化。`TaskOutput` 声明纯等待型，是全组唯一豁免判活的工具。工具经工具运行时注册，权限、输入校验与输出治理同其他工具。

### 6.3 HTTP 接口（v2 对内）

后台任务相关的 HTTP 接口注册在 v2 的 internal 数组：不进 OpenAPI spec，不生成 SDK 方法，由 TUI 与 ACP 经 sdk-gap 手写调用。路径前缀为 `/api/v2`，认证照常进行。接口以代码仓 `core-openapi` 的 `v2/task` 契约常量和 `core_wire::requests::task`、`core_wire::responses::task` 的类型为准，下表由其整理。

| op | 方法与路径 | 作用 | 认证 scope | 触发事件 |
|---|---|---|---|---|
| `task.list` | `GET /task` | 列任务，可按 `session_id`、`status` 过滤 | `tasks:read` | 无 |
| `task.get` | `GET /task/{taskId}` | 查任务详情 | `tasks:read` | 无 |
| `task.cancel` | `POST /task/{taskId}/cancel` | 取消任务，按编号形态分流：会话请求编号中止会话，其他编号查各会话任务表后终止 | `tasks:write` | `session.aborted_silent` / `session.idle` / `team.member.terminated`（agent 任务时） |
| `session.subagent_recovery_list` | `GET /session/{sessionID}/subagent-recovery/candidates` | 扫描崩溃子代理的恢复候选 | `sessions:read` | 无 |
| `session.resumeSubagent` | `POST /session/{sessionID}/subagent-recovery` | 按选择的 agent 列表执行恢复 | `sessions:write` | 无 |

`task.*` 三个接口的出入参：

| 位置 | 字段 | 类型 | 必填 | 说明 |
|---|---|---|---|---|
| `path` | `taskId` | `string` | 是 | 任务 ID（`task.get` / `task.cancel`） |
| `query` | `session_id` | `string` | 否 | 会话 ID（`task.list`） |
| `query` | `status` | `enum(pending / running / completed / failed / cancelled)` | 否 | 状态过滤（`task.list`） |
| 出参 `id` | `string` | 是 | 唯一标识 |
| 出参 `kind` | `string` | 是 | 种类标识 |
| 出参 `status` | `enum(pending / running / completed / failed / cancelled)` | 是 | 状态值 |
| 出参 `session_id` | `string` | 否 | 会话 ID |
| 出参 `prompt_id` | `string` | 否 | 仅 `status=started` 时返回，其余为空串 |
| 出参 `title` | `string` | 否 | 标题 |
| 出参 `output_summary` | `string` | 否 | 输出摘要 |
| 出参 `created_at` | `string` | 是 | 创建时间，epoch 毫秒 |
| 出参 `updated_at` | `string` | 是 | 更新时间，epoch 毫秒 |

`task.get` 与 `task.cancel` 在任务不存在时返回 404 `task.not_found`。

恢复两个接口的出入参：

| op | 位置 | 字段 | 类型 | 必填 | 说明 |
|---|---|---|---|---|---|
| `session.subagent_recovery_list` | `path` | `sessionID` | `string` | 是 | 会话 ID |
| | 出参 `[]` | `agentId` | `string` | 是 | 子代理标识 |
| | | `apiError` | `boolean` | 是 | 是否 API 错误 |
| | | `errorType` | `enum(rate_limit / api_error / no_response_requested)` | 是 | 错误类型 |
| | | `status` | `enum(recommended_retry / manual_retry)` | 是 | 推荐恢复或手动恢复 |
| | | `summary` | `string` | 是 | 会话摘要 |
| `session.resumeSubagent` | `path` | `sessionID` | `string` | 是 | 会话 ID |
| | `body` | `agentIds` | `array<string>` | 是 | 显式选择的 agent 列表 |
| | 出参 `attempts[]` | `agentId` | `string` | 是 | 子代理标识 |
| | | `success` | `boolean` | 是 | 是否成功 |
| | | `outputFile` | `string, null` | 否 | 输出文件路径 |
| | | `error` | `string, null` | 否 | 错误信息 |
| | 出参 `statusPayload.kind` | `enum(subagent_recovery_notification / background_task_status)` | 是 | 种类标识 |
| | 出参 `statusPayload.resumeEntries[]` | `agentId` | `string` | 是 | 子代理标识 |
| | | `errorType` | `enum(rate_limit / api_error / no_response_requested)` | 是 | 错误类型 |
| | | `recovered` | `boolean` | 是 | 是否已恢复 |
| | | `outputFile` | `string, null` | 否 | 输出文件路径 |
| | | `error` | `string, null` | 否 | 错误信息 |
| | 出参 `rejectedAgentIds` | `array<string>` | 是 | 被拒绝的 agent 列表 |

两个恢复 op 都带可选 query `directory` 与 `workspace`，二选一定位工作目录。

两个恢复接口已注册到 v2 internal 路由，路径与类型取自 `core-openapi` 的 `session.subagent_recovery_list` 与 `session.resumeSubagent`。契约侧 `errorType` 新增 `process_crashed`，表示宿主进程退出时任务仍在运行。

**与注册表的对应关系**：

- `task.list` / `task.get` 当前只投影会话请求任务（运行中与已中止两类），不列运行时后台任务。本插件接入后，`task.list` 需合并注册表中 `owner` 等于过滤会话的任务；这是对内接口，可以演进，但 TUI 的 gap 调用需同步。
- `task.cancel` 按 `taskId` 前缀分流：会话请求编号走中止会话；运行时任务编号（类型前缀加随机串）走本插件的 `stop`。本插件提供 `JobId` 的前缀判定函数，路由层据此分流，不在路由里枚举任务类型。
- 规格没有任务输出读取的 HTTP 接口：TUI 读输出走 `task.*` 事件里的 `output_file` 直接读文件，模型读输出走 `TaskOutput` 工具。本插件不新增输出读取接口。
- 规格没有独立的 `terminate` 接口：终止统一经 `task.cancel`。

## 7. 观察哨

> **实现状态**：判活哨与疑似等待输入哨本期不实现。两者的判定、迁移与事件契约尚未
> 定稿（见 §13 第 2 项），本期只交付容量守卫。`Stalled` 状态与 `Liveness` 的判活
> 语义随之延后，注册表当前不迁移到 `Stalled`。

三类观察在同一任务上独立运行，互不复用判定：

| 观察哨 | 周期 | 判定 | 产出 |
|---|---|---|---|
| 判活哨 | 活动驱动，无轮询 | 30 分钟无真实活动（输出增长或 `report_progress`），`PureWait` 豁免 | `Stalled` 迁移；活动恢复回落 `Running`。停滞事件待契约补入（§9） |
| 疑似等待输入 | 5s | 45s 无输出增长且尾部 1KB 匹配交互提示模式 | 只告警不终止；纯慢命令保持沉默。告警事件待契约补入（§9） |
| 容量守卫 | 每次写入 | 累计写入超过上限 | 写截断提示，置 `truncated`；进程类任务终止 |

判活采用单次定时器：活动刷新时重置定时器，短任务零额外开销，不使用周期轮询。

## 8. 恢复

```mermaid
flowchart TD
    A["进程崩溃 / 重启"] --> B["内存登记表为空<br/>磁盘留有运行归档、输出文件、会话转录"]
    B --> C["list_recovery_candidates(session)"]
    C --> D["扫描运行归档：崩溃时 Running 的记为 Failed<br/>按保留期（默认 24h）淘汰"]
    D --> E["分类：推荐（崩溃或 API 错误类且父会话未处理）/ 手动"]
    E --> F["返回候选列表"]
    F --> G["用户显式选择 → execute_recovery(session, ids)"]
    G --> H{"归档存在且可恢复？"}
    H -->|"否"| X["failed: task_id + reason"]
    H -->|"是"| I["复用原 JobId 重建记录，状态 Failed<br/>输出文件挂回，未读基线归零"]
    I --> J["发 task.started + task.notification<br/>契约无恢复标记字段"]
    J --> K["返回 recovered"]
    K --> L["Agent 循环投递通知"]
    L --> M["模型重新发起工具调用<br/>权限与治理同链"]
    M --> N["生产方重新 start，走完整登记流程"]
```

注册表只重建可读记录，不重跑。重跑必须经模型发起新的工具调用，才能经过权限裁决；注册表自调工具管线会形成没有 Turn 上下文的合成调用方。`new_task_id` 在此语义下恒等于 `task_id`。

## 9. 事件

事件类型与字段以代码仓 `core_wire::events::task` 为准，四个事件均已收入 `Event` 联合体并全量公开。信封统一为 `{ id, type, properties }`。

| 事件 | 时机 | `properties` 必填字段 | `properties` 可选字段 |
|---|---|---|---|
| `task.started` | 登记提交（恢复重建时同样发） | `sessionID`、`task_id`、`description` | `agent_type`、`tool_use_id`、`task_type`、`workflow_name`、`prompt`、`run_id`、`turn_id`、`parent_agent_id` |
| `task.progress` | 生产方上报进度 | `sessionID`、`task_id`、`description` | `agent_type`、`tool_use_id`、`usage`、`last_tool_name`、`summary`、`workflow_progress` |
| `task.notification` | 结算 | `sessionID`、`task_id`、`status`、`output_file`、`summary` | `agent_type`、`tool_use_id`、`usage`、`foreground`、`cancelled` |
| `task.subagent_idle` | 计数归零 | `sessionID` | `parent_session_id`、`runningSubagents` |

字段填写约定：

| 字段 | 填写 |
|---|---|
| `task_id` | 注册表分配的 `JobId` |
| `description` | `JobSpec.label` 的首行，命令类为命令文本，Agent 类为工具入参的短描述 |
| `task_type` | `JobSpec.kind` 的字符串值 |
| `tool_use_id` | `JobSpec.tool_call` 的调用标识 |
| `turn_id` | `JobSpec.owning_turn` |
| `parent_agent_id` | 父会话标识，仅嵌套派生时填写 |
| `output_file` | 输出文件路径；无输出文件时填空串（schema 必填） |
| `summary` | 结算摘要；无值时填空串（schema 必填） |
| `usage` | `{ total_tokens, tool_uses, duration_ms }` |
| `foreground` | 对应 `is_foreground_sync`：true 表示结果已经由工具结果同步返回，消费端不再入队 |
| `cancelled` | 对应 `is_user_cancel`：由用户或外部接口发起终止时为 true |
| `status` | `completed` / `failed` / `stopped` 三值；注册表的 `Terminated` 投影为 `stopped` |

路由：事件同时投递任务自身会话与父会话。事件发布失败只记日志，不影响任务；发布在调用线程同步执行，不开启后台任务。

**契约缺口**（代码仓事件定义中不存在，见 §13）：

- 没有 `task.stalled`。判活哨迁移到 `Stalled` 时无事件可发，界面与模型都看不到停滞。工具域旧详设和 DSH 都要求这个事件，需要补入契约。
- 没有 `task.removed`。会话释放时注册表移除记录，界面无法得知某一行应消失。
- `task.notification` 没有 `counts_as_subagent` 与 `is_recover` 字段。前者只用于注册表内部计数，不需要出契约；后者对应"恢复重建"的场景，目前只能靠 `task.started` 之后再发一条 `task.notification` 让消费端推断。

## 10. 可靠性与 DFX

| 维度 | 场景 | 方案 |
|---|---|---|
| 一致性 | 结算竞态 | `notified` CAS，首个终态生效，迟到结果丢弃 |
| 一致性 | 后台化与完成撞车 | 前台态 `finish` 视为同步完成直接移除；工具侧置已通知并剥离后台编号 |
| 资源 | 会话关闭残留任务 | 按会话归属批量终止，不误杀其他会话 |
| 资源 | 关停时终止回调抛错 | 记录强制 `Failed` 并告警，不阻塞关停 |
| 资源 | 输出失控 | 5GB 守卫写截断提示并终止进程类任务 |
| 性能 | 大输出 | 输出文件直写，注册表零搬运；读取分页 8MB |
| 性能 | 无任务 | 登记表为空，观察哨不运行 |
| 安全 | 跨会话访问 | 每次 read/stop/list 校验 owner |
| 安全 | 日志 | 不记录命令文本、输出内容、绝对路径；只记 task_id、kind、状态与原因 |

## 11. 配置

| 配置项 | 默认 | 说明 |
|---|---|---|
| `CODEAGENT_MAX_RUNNING_SUBAGENTS_PER_SESSION` | 10 | 每会话存活任务上限 |
| `CODEAGENT_TASK_OUTPUT_MAX_SIZE` | 5GB | 单任务输出文件上限 |
| `CODEAGENT_TASK_READ_MAX_SIZE` | 8MB | 单次读取上限 |
| `CODEAGENT_TASK_STALL_TIMEOUT_MS` | 1800000 | 判活阈值 |
| `CODEAGENT_TASK_STALL_TAIL_WINDOW_MS` | 45000 | 疑似等待输入的检测窗 |
| `CODEAGENT_TASK_FOREGROUND_TIMEOUT_MS` | 120000 | 前台默认超时，触发自动后台化（判定在触发方） |
| `CODEAGENT_TASK_RECOVERY_GRACE_PERIOD_MS` | 24h | 恢复候选保留期 |
| `task.output.dir` | 会话目录下 | 输出目录 |

插件只接收类型化配置，不直接读取环境变量。

## 12. 测试与验收

测试入口 `tests/jobs.rs`，辅助模块放 `tests/support/`。

| 场景 | 验证点 |
|---|---|
| 登记准入 | 会话不存活、配额已满、输出创建失败均不留下记录与资源 |
| 后台化 | 前台任务 promote 后编号不变，输出连续 |
| 结算 | 并发 finish 只结算一次；迟到结果丢弃；三路抑制各一例 |
| 停止 | 进程类与代理类各一例；重复停止幂等；`UnsupportedType` |
| 读取 | 阻塞至三终态；`Stalled` 超时返回且不置已通知；分页与截断 |
| 判活 | 活动刷新重置；同一停滞期仅一次通知；回落后重新等满；`PureWait` 豁免 |
| 清理 | 多会话并发只清本会话；关停不死锁 |
| 恢复 | 候选分类；重建记录可读；失败候选不阻塞其余 |
| 工具组 | TaskOutput 旧别名与旧参数归一化；TaskStop 错误码 |

## 13. 待确认

### 13.1 本期实现范围与遗留决策

以下事项在实现中做出取舍，需要产品或架构确认。每项列出"不决策会怎样"的实际影响。

| # | 事项 | 当前实现 | 不决策的影响 |
|---|---|---|---|
| B | 进程类任务的输出重定向 | 子进程执行器只有 `Inherit` 与 `Capture`，没有"重定向到文件"；进程类任务由启动闭包自行落盘，注册表只持路径。这是子进程契约的既有缺口，不是本插件引入的 | 每个进程类生产方都要自己处理输出落盘与容量守卫；注册表的 5GB 上限对进程类任务不生效 |
| C | `task.cancel` 分流 | 只处理运行时任务编号；会话请求编号中止会话的分支未接入 | TUI 对"正在执行的对话轮次"调 `task.cancel` 会得到 404，需要它继续走原有的会话中止接口 |
| D | `task.list` / `task.get` 合并 | 只投影注册表任务，未合并会话请求任务 | TUI 的任务列表看不到"当前轮次"这一项，与设计稿的展示不一致 |
| E | 恢复接口 | 已实现：任务登记时写运行归档，结算时撤销；崩溃后遗留的归档按 `process_crashed` 列为候选，`session.resumeSubagent` 复用原编号重建可读记录。会话转录这一路候选（`agent-*.jsonl`）尚未接入 | 崩溃重启后可以找回断掉的任务；转录来源要等 Agent 循环订阅 `task.notification` 落地后补 |
| F | 模型面工具归属 | 已决策并实现：`TaskOutput` / `TaskStop` 拆为工具域独立 L2 `tool_task`，只依赖 `task-jobs-contracts`；注册表 crate 不再依赖工具契约 | 已关闭 |
| G | HTTP 鉴权 scope | 契约声明 `tasks:read` / `tasks:write`，宿主当前按 HTTP 方法区分读写 | 设备令牌无法被单独授予"只能取消任务"或"只能读任务"的权限；读与写仍是全有或全无 |
| # | 事项 | 去向 |
|---|---|---|
| 1 | `background_jobs` L2 同时承载模型侧任务注册表与现有进程内协作任务宿主，需确认职责合并口径 | 架构评审 |
| 2 | 契约缺少 `task.stalled` 事件，判活哨与疑似等待输入哨的迁移和告警无法对外透出 | 需在 `core_wire::events::task` 补入事件并收入 `Event` 联合体 |
| 3 | 契约缺少 `task.removed` 事件，会话释放后界面无法得知记录已移除 | 同上；或确认界面只靠列表刷新收敛 |
| 4 | 契约没有后台任务输出读取接口，TUI 只能按 `output_file` 直读文件，无法断线续读 | 是否按 DSH `job.follow` 形态新增 v2 internal 接口 |
| 5 | `task.list` / `task.get` 目前只投影会话请求任务，接入后需合并注册表中属于该会话的任务 | TUI 的 gap 调用需同步 |
| 6 | Agent 循环订阅 `task.notification` 后的入队与续跑规则（过滤、两时机、同批合并） | 已实现插队注入与过滤（前台跳过、无实例丢弃），见[任务通知注入](agent-runtime/15-task-notification-injection.md)；同批合并与跨轮预算仍待定 |
| 7 | 归纳类任务只广播开始、不发进度与结束通知，注册表需按生产方声明支持该变体 | 与 context-management 对齐 |

## 变更记录

| 日期 | 内容 |
|---|---|
| 2026-12-07 | 首版 |
