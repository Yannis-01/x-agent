# Agent协同 · Agent Team 设计：分屏成员后端（tmux / iTerm2）

> **变更类型**：能力补齐设计——把"分屏成员"从 ⛔ 后置占位补成可实施的详细设计
> **创建日期**：2026-12-15
> **关联文档**：[方案概述](01-overview.md)、[技术选型](02-technology-selection.md)、[团队生命周期](03-team-lifecycle.md)、[成员执行轮次与回收](04-member-runs-and-reclaim.md)、[心跳与存活判定](05-liveness-and-heartbeat.md)、[异常场景](07-exceptions.md)、[核心 trait 设计](09-core-trait-design.md)、[配置](17-config.md)、[外部依赖](18-external-dependencies.md)
> **约束**：不改变 in-process 成员的语义与既有契约错误码；显式请求分屏失败时**不得**静默改走进程内（F-TC-03）；团队档案仍是名册的唯一事实源，成员宿主**不写档案**；跨进程只经"文件 + 一次性进程启动"两类事实通信，不引入新的后台服务
> **文档定位**：本文补 `17-config.md` §8 待落地清单中的 `teammateMode` 的 `auto`/分屏枚举、`01-overview.md` 实现要点第 6 条、`05-liveness-and-heartbeat.md` §4.1.2 的"设计先定"部分，以及 `09-core-trait-design.md` 里 `TeamBackend::Tmux`/`Iterm2` 两个占位取值。落地顺序见第 19 节。

---

## 1. 目标与非目标

### 1.1 目标

1. `teammateMode` 接受 `auto` / `in-process` / `tmux` / `iterm2` 四个取值，建队时定稿并在会话级团队状态里缓存，成员派生按它选择后端。
2. `auto` 按固定顺序探测并选择后端：已有降级标记 → 非交互启动 → tmux（当前已在 tmux 内）→ iTerm2（macOS 且 iTerm2 在前台/可驱动）→ 外部 tmux（另起会话）→ 记录本会话降级并通知一次。
3. `tmux` / `iterm2` 显式请求：宿主具备能力时**真的**在终端分屏里拉起成员宿主进程；不具备时返回 `UnsupportedRuntime`，文案带可操作的前置说明，**绝不**静默改走进程内。
4. 分屏成员与进程内成员共享同一套团队事实：同一条 `Member` 行、同一份档案、同一个邮箱布局、同一张存活阈值表、同一套关闭/终止/回收语义。
5. 成员存活判定在跨进程形态下由**成员写、leader 只读的租约文件**承载；租约同时区分"进程活着"与"循环在动"，复用 60/300/600/60/30 秒阈值 + 30 秒缓冲。
6. 成员进程崩溃、卡死、被机器重启遗留的残留，都能被 leader 侧判死并按"先协商、再 SIGTERM、最后 SIGKILL"收场；孤儿回收不误删仍在运行的团队。

### 1.2 非目标

- 不引入常驻的第二个后台服务、事件总线或 RPC 框架：控制通道与结果回传都用团队目录里的文件 + 一次性子进程完成。
- 不同步支持"成员再建成员"（花名册仍扁平）、不改变子代理 `Agent` 工具的团队分支。
- 不在本轮接通跨进程审批回传（成员进程内审批按非交互语义收敛，见第 13 节）。
- 不引入 `session-worktree` 成员工作副本隔离（仍与 leader 共用 cwd；该能力单独设计）。
- 不改变 `task.*` 事件与 5 个团队 REST 的现状（仍按 `01-overview.md` §2 第 10 条的未落地清单处理）。

---

## 2. 术语与现状

| 术语 | 含义 |
|---|---|
| 分屏成员 | 在 tmux / iTerm2 终端页里以独立 OS 进程运行的团队成员；与 leader 不在同一进程 |
| 成员宿主 | 被分屏拉起的进程，负责跑成员会话的轮次、写租约、写结果文件；是同一个 `codeagent` 可执行文件的内部启动模式 |
| 租约 | `members/<member_id>/lease.json`，成员侧单写者、原子替换；leader 只读 |
| 控制期刊 | `members/<member_id>/control.jsonl`，leader 追加命令、成员宿主按游标消费 |
| 结果文件 | `members/<member_id>/outbox/<round>.json`，成员宿主写一轮结果；leader 读后结算 |

现状（2026-12-15 核对；以下是**本轮改动前**的事实）：

| 事实 | 位置 | 结论 |
|---|---|---|
| 显式 tmux / iTerm2 一律拒绝 | `crates/core/plugins/execution-and-scheduling/agent-coordination/src/team/location.rs` 的 `InProcessLocation::resolve_location` | 本期唯一的解析路径 |
| 派生固定按 `RuntimeLocation::Auto` 解析，且会话状态每次传 `TeamSessionState::default()` | `team/mod.rs` 的 `create_member_as` | 请求的位置无处可传、降级标记无法跨调用保留 |
| `RuntimeBackend` 只有 `InProcess` | `crates/core/contracts/agent-coordination-contracts/src/team/type.rs` | 分屏后端没有可选值 |
| `Member.backend` 已有 `TeamBackend::Tmux` / `Iterm2` 占位 | 同上 | 档案字段就绪，缺生产者 |
| `teammateMode` 没有被任何代码读取 | `src/config.rs` 只读三个门控环境变量 | 配置项整条缺失 |
| 存活判定只读 `AgentRuntimeService::status()` | `team/liveness.rs`（模块文档"能力边界"） | 跨进程成员无法观测 |
| 租约字段、双层判死、终止升级已在设计里定形 | `05-liveness-and-heartbeat.md` §4.1.2 | 本文把它落到接口与文件格式 |

本轮（S1）之后的变化：`RuntimeBackend` 有三个取值；`UnsupportedRuntime` 带可操作 `hint`；运行位置
解析改为 `ProbingLocation` + 能力快照 + `select_backend`，返回实际后端与降级原因；协调器把会话级
降级状态**跨派生保留**；`TeamPaths` 增加成员目录五条路径；新增控制期刊 / 启动器 / 租约判定三个
基础设施模块（第 19 节逐项列状态）。


---

## 3. 进程与所有权模型

```
leader 进程（宿主，装配 attempt）
 ├─ TeamCoordinator ── 档案 team.json（唯一写者）
 │                   ├─ 邮箱 mailbox/<recipient>/<sender>.jsonl（每 (sender,recipient) 单写者）
 │                   ├─ 派生：写 spec.json → 启动器 → tmux/iTerm2 分屏
 │                   └─ 巡检：读 lease.json + outbox/*.json → 结算 → 写邮箱 + 唤醒 leader
 └─ 成员宿主进程（tmux pane / iTerm2 split pane，同一可执行文件）
      ├─ 会话转录 {data-dir}/projects/<cwd>/<member_session>/（唯一写者）
      ├─ lease.json（唯一写者，每 15s 原子替换）
      ├─ outbox/<round>.json（唯一写者，每轮一份）
      └─ 读 control.jsonl（只读消费，leader 追加）
```

固定约束：

1. **档案只有 leader 写**：成员宿主不打开 `team.json`，也不写 `session-meta` 的归属指针（指针由 leader 在派生时写）。这样档案保持"单写者 + 原子替换 + `revision` CAS"，第 02 节"不需要跨进程文件锁"的结论继续成立。
2. **租约只有成员写**：leader 只读。写入由成员宿主的 15 秒心跳任务完成，主循环只更新进程内原子量（第 10 节）。
3. **邮箱分片仍按 (发送者, 收件人) 单写者**：成员宿主写自己发往 leader 的分片；leader 写自己发往成员的分片。跨进程不出现两个写者争同一文件。
4. **成员会话转录只有成员宿主写**：leader 只经会话服务读取，绝不打开同一文件写入；成员的 `session_id` 就是 `member_agent_id`。
5. **一次派生只拉起一个成员宿主进程**：不按轮拉起进程（否则每轮都要重建模型上下文、身份与工具面，且租约/会话归属都要重开）。

---

## 4. 配置：teammateMode

### 4.1 取值与默认

| 取值 | 语义 | 默认 |
|---|---|---|
| `auto` | 按第 5 节顺序探测；缺分屏能力时记本会话降级并通知一次，成员仍以进程内形态运行 | ✅ |
| `in-process` | 强制进程内；不探测、不降级 | |
| `tmux` | 显式 tmux 分屏；宿主不具备能力时 `UnsupportedRuntime` | |
| `iterm2` | 显式 iTerm2 分屏；宿主不具备能力时 `UnsupportedRuntime` | |

- 取值复用契约的 `RuntimeLocation`（`auto` / `in_process` / `tmux` / `iterm2`），不新造第二套枚举；配置层只做"字符串 → `RuntimeLocation`"的解析与错误文案。解析接受 `in-process` 与 `in_process` 两种写法（大小写不敏感），与命令行习惯兼容。
- 非法取值返回参数错误（`InvalidMode { mode }`，`mode` 取原样输入），不静默回退 `auto`：用户显式配置了分屏却发现成员跑在进程内，是最坏的误会。
- 建队时读取并缓存在会话级团队状态（按团队名索引的 `BTreeMap`，与识别色计数同一层），后续派生复用；`restore_team_context` 不重新读取配置，恢复出的团队沿用建队时的模式（旧档案没有该字段时按 `auto`）。
- **本轮状态**：字符串解析（`team::mode`）与会话级**降级状态**的跨派生保留已落地；"模式按团队缓存、建队时定稿"与请求字段属于 S2（见第 19 节）。


### 4.2 与开关的关系

`--agent-teams` / `CODEAGENT3_EXPERIMENTAL_AGENT_TEAMS` 仍只决定团队能力是否启用，与 `teammateMode` 正交：特性关闭时建队一律 `FeatureDisabled`，不进入探测。

### 4.3 配置来源

本期按"宿主注入的默认值 + 建队请求显式值"两级：

1. 宿主在装配时给出默认 `RuntimeLocation`（企业宿主可从自己的 settings 读 `teammateMode`，再作为默认值传入）；缺省 `auto`。
2. `TeamCreate` 工具接受可选 `teammate_mode` 入参，覆盖默认值；`CreateTeamRequest` 增可选字段（缺省按 `auto`），旧调用方与旧档案不受影响。
3. 两级都不是"环境变量直读"：业务插件不得绕过环境管理服务读系统变量，这条对新增配置同样生效。

**本轮状态**：第 2 条已接线——`TeamCreate` 接受可选 `teammate_mode`（`auto` / `in-process` /
`tmux` / `iterm2`），非法取值在入参校验阶段按参数错误拒绝，模式随建队请求进入团队级缓存并在
派生时复用；第 1 条（宿主注入默认值 / 企业 settings）仍未接线，缺省值固定 `auto`（S2）。



---

## 5. 能力探测与 auto 决策链

### 5.1 探测输入（一次快照，确定性）

探测只读**一份进程启动期快照**，不在每次派发时重新读环境（否则同一会话里前后两次派发可能落到不同后端）：

| 事实 | 来源 | 用途 |
|---|---|---|
| `interactive` | 宿主的 `LaunchMode`（`-p` 等一次性运行为非交互） | 非交互时不能保证有人看着终端页，`auto` 直接落进程内并记录降级原因 |
| `inside_tmux` | 快照里的 `TMUX` 变量存在 | 可在当前 tmux 服务里 `split-window` |
| `tmux_available` | `SubprocessExecutor::resolve_executable("tmux")` 成功 | 可另起外部 tmux 会话；S1 固定为 `false`，接启动器时再探测 |
| `inside_iterm2` | 目标平台为 macOS 且 `TERM_PROGRAM` 为 iTerm.app | 可用 AppleScript 驱动 iTerm2 分屏 |

| `os` | 编译目标平台 | Windows 只可能 `in-process`；iTerm2 只可能 macOS |

探测结果是一个 `HostEnvironment` 纯数据快照，由端口 `RuntimeProbe` 提供；测试注入不同快照即可覆盖全部分支，无需真的启动 tmux。

### 5.2 `auto` 决策顺序（固定，与合并设计 §2.3.3-2 一致，再加"宿主未配置"短路）

1. 会话已带降级标记（`TeamSessionState::location_degraded`）→ `InProcess`，**不重复探测**。
2. 宿主没有配置成员宿主（S2 之前恒为此形态）→ `InProcess`，降级原因
   [`DegradeReason::HostNotConfigured`]，显式分屏按同一条原因拒绝。
3. 非交互启动（`interactive = false`）→ `InProcess`，降级原因 `non_interactive`，通知一次。
4. `inside_tmux` → `Tmux`（当前 tmux 服务内分屏）。
5. macOS + iTerm2 → `Iterm2`。
6. `tmux_available` → `Tmux`（外部 tmux 会话）。
7. 以上都不成立 → `InProcess`，降级原因 `no_host`，通知一次。

第 3 条是设计新增的短路：成员宿主都没有，先探测 tmux 只会给出"能分屏但不能用"的假象。第 4～7
条仍是原设计的顺序；第 5 条排在第 6 条之前：用户就在 iTerm2 里，把成员放进同一个窗口比另开一个
tmux 会话更符合"分屏"的直觉。

决策是一个纯函数 `select_backend(requested, &HostEnvironment, degraded, host_configured) ->
Result<Selection, _>`：

```rust
/// 一次运行位置解析的结果。
pub struct Selection {
    /// 实际采用的成员后端。
    pub backend: RuntimeBackend,
    /// `auto` 降级成进程内的原因；显式请求与非降级解析为 `None`。
    pub degraded: Option<DegradeReason>,
}
```

`DegradeReason` 是固定枚举（`NonInteractive` / `NoHost` / `HostNotConfigured`），用于提示文案与
日志属性；不进入档案。

### 5.3 显式请求

- `in-process`：恒成功，不探测。
- `tmux` / `iterm2`：只检查**该后端**的前置条件。不满足时返回
  `UnsupportedRuntime { location, hint }`，`hint` 给出可操作说明（如"install tmux and start the
  agent inside a tmux session"、"iTerm2 split panes require macOS with iTerm2 running"）。
  **不允许**降级。
- `hint` 是契约 `UnsupportedRuntime` 的新增可选字段，只用于**展示**（工具错误载荷、界面）；
  `Display` 保持稳定文案（`runtime location <name> is not supported`），不随本机事实变化。错误码
  仍是 `unsupported_runtime`，不变。


### 5.4 降级的通知

降级只在**建队后第一次派生**时发生一次：协调器写 `TeamSessionState::location_degraded`，同一会话后续派生直接读标记，不重复探测、不重复记录。显式请求分屏失败时**不**置降级标记（用户要求的是分屏，失败就是失败）。

**本轮状态**：标记的写入、跨派生保留与一条 `WARN`（属性只有团队名、后端与降级原因）已落地；
"把原因追加到 leader 的下一轮通知（附件注入路径）"属于 S2——通知要复用 `context/attachments`
的注入通道，不能从协调器直接拼一段文本给模型。


---

## 6. 成员宿主（member host）

### 6.1 入口

成员宿主是同一个可执行文件的内部启动模式（例如 `codeagent --team-member <spec 路径>`），与 `-p/--print` 同层：非交互、标准输出只留给自身诊断，生命周期由装配后的服务驱动。它不是新二进制，避免分发与版本漂移。

### 6.2 启动规格（leader 写，成员只读）

`members/<member_id>/spec.json`：

| 字段 | 说明 |
|---|---|
| `team_name` / `member_name` / `member_id` | 归属；成员名用于邮箱与日志 |
| `member_agent_id` / `leader_session` / `leader_agent_id` | 会话与身份（`session_id` = `member_agent_id`） |
| `backend` | `tmux` / `iterm2`；决定终止策略与租约字段 |
| `cwd` | 工作目录（本期等于 leader 的 cwd） |
| `model` / `permission_mode` / `force_plan` | 派生时的成员配置，原样交给第一次运行 |
| `system_prompt` | 成员的固定系统提示（与进程内成员同一句话，由 leader 写进 spec，宿主不自己拼） |
| `initial_task` | 第一轮的 prompt |
| `control_dir` | `members/<member_id>`（控制期刊、租约、outbox 都在其下） |
| `lease_path` / `control_path` / `outbox_dir` | 绝对路径（宿主不猜目录） |

### 6.3 宿主行为

1. 等运行时就绪（与 `-p` 相同的等待），以 `session_id = member_agent_id`、`parent_session_id = leader_session`、`agent = "teammate"` 创建会话；会话已存在时 `open_session` 恢复，不重复创建。
2. 组装 `AgentOptions`：身份 `extras`（`codeagent.team.*` 四个键）、`agent_type = teammate`、`source = team`、模型/权限模式/系统提示来自 spec；与进程内成员的组装口径**逐字段一致**，否则同一成员在两种后端下的行为会分叉。
3. 启动 15 秒心跳任务：读进程内原子量（阶段、`progress_seq`）写租约（第 10 节）。
4. 循环：取第一条命令 → `run_agent` + `wait_submission` → 写 `outbox/<round>.json`（结果摘要、完成情况、失败原因）→ 回到取命令。
5. 命令来源：首先处理 spec 里的 `initial_task`（第 1 轮），之后按游标消费 `control.jsonl`。收到 `shutdown` 时在当前轮自然结束后退出；收到 `terminate` 时立即 `abort` 当前轮并退出。
6. 退出前写最后一份租约（`phase = terminating`，`expires_at` 不续），并删除自己的 `pid` 有效性（见第 10 节的"进程已退出"判据）。

### 6.4 宿主的权限边界

- 宿主只写自己 `members/<member_id>/` 目录下的租约、outbox 与自己的邮箱分片，**不写** `team.json`、不写 `session-meta`、不删任何目录。
- 宿主不读别的成员的目录，不读 leader 的会话转录。
- 宿主不注册工具、不发 SSE 事件：团队成员的工具面、审批与身份由现有插件在同一进程内装配（宿主跑的是完整装配，只是不担任 leader）。

---

## 7. 启动器（tmux / iTerm2）

### 7.1 tmux

| 场景 | 命令形态 |
|---|---|
| 已在 tmux 内 | `tmux split-window -d -P -F "#{pane_id}" -c <cwd> -- <member host argv>` |
| 外部 tmux | `tmux new-session -d -P -F "#{pane_id}" -s <team>-<member> -c <cwd> -- <member host argv>`，随后 `tmux set-option -t <session> remain-on-exit on` |

- 用 `-P -F "#{pane_id}"` 拿回可寻址的 pane 标识；pane 标识写进成员行的"页标识"（`Member` 的页字段）与租约的 `pane_id`。
- 命令参数一律走 argv，不拼 shell 字符串：成员名与路径里可能出现 `;`、空格、引号，拼接会产生命令注入面。
- pane 创建失败（tmux 服务不可用、目标会话不存在）时，派生失败并把成员行撤回——与进程内派生的失败路径同一套回滚。

### 7.2 iTerm2

- 用 `osascript` 驱动：`tell application "iTerm2"` → 当前窗口 → 垂直分屏 → `write text "<member host 命令行>"`。
- 命令行按 POSIX shell 单引号规则转义（`'` → `'\''`），因为 `write text` 经 shell 解释；转义是纯函数并有单测覆盖引号、换行、反斜杠用例。
- 只支持 macOS；非 macOS 或 iTerm2 不在运行时按第 5.3 节拒绝，不做"退化成普通后台进程"的替代（用户要的是可见的分屏）。
- 拿不到 pane 标识时（AppleScript 返回值不稳定），以 `pid` 与租约为准；空 pane 标识只影响"精确关闭该 pane"，不影响判死。

### 7.3 启动器端口

```rust
/// 在终端里拉起一个成员宿主的端口。
pub trait PaneLauncher: Send + Sync {
    /// 按启动规格开一个分屏；返回可寻址的 pane 与进程信息。
    fn launch(&self, spec: LaunchSpec) -> Result<LaunchedPane, AgentCoordinationError>;
    /// 关闭一个分屏（先尝试优雅，再强制）。
    fn close(&self, pane: &LaunchedPane) -> Result<(), AgentCoordinationError>;
}
```

生产实现用 `SubprocessExecutorService`（一次性子进程 + 解析可执行文件），不直接 `std::process`：沙箱、环境清洗与可执行文件解析走统一入口。测试用记录型替身，断言 argv 与失败处置。

---

## 8. 控制通道

### 8.1 为什么是文件期刊

| 方案 | 优点 | 缺点 | 结论 |
|---|---|---|---|
| 本地 socket / 命名管道 | 低延迟、可双向 | 需要监听、端口/路径分配、连接认证、Windows/Unix 两套实现；成员崩溃后半开连接要另写清理 | 不采用 |
| tmux `send-keys` | 零额外设施 | 只能发文本，不能结构化；成员没在读取时按键会丢；不可回执 | 不采用 |
| **只追加的控制期刊 + 结果文件** | 与既有邮箱同构（单写者、追加、游标）；崩溃后可按游标重放；跨平台；无需认证（目录已在权限白名单内） | 延迟以巡检周期为界（15s/30s），不适合亚秒级插话 | **采用** |

延迟边界写进设计：成员宿主在轮次之间按轮询间隔读期刊；运行中的 `steer` 延迟按宿主轮询间隔（默认 500ms）计，不承诺实时。leader 侧结算延迟按巡检周期（15s/30s）计。

### 8.2 文件格式

`control.jsonl` 每行一个 JSON 对象：

| `kind` | 载荷 | 语义 |
|---|---|---|
| `round` | `{ "prompt": string, "request_id": string }` | 派一轮工作；已消费的 `request_id` 幂等丢弃 |
| `steer` | `{ "prompt": string }` | 对运行中的轮次插话（转成 `run_agent(steer = Some(true))`） |
| `shutdown` | `{ "request_id": string }` | 协商关闭：当前轮结束后退出 |
| `terminate` | `{}` | 立即终止：`abort` 当前轮并退出 |

游标是成员宿主内存里的 `(offset, 已处理 request_id 集合)`：重启后从 0 重放，靠 `request_id` 去重，因此写方可以"先写命令、再启动宿主"，不需要握手。

### 8.3 投递语义

- **至少一次**：leader 追加命令后不等待回执；重复投递由 `request_id` 去重。不做"恰好一次"：多写一条 `round` 的最坏后果是多跑一轮，比丢命令好。
- 命令文件只由 leader 追加（单写者），宿主只读；轮转在解散团队时随目录删除。
- `steer` 与 `shutdown` 的顺序由文件顺序决定；`terminate` 一旦出现，宿主不再消费其后的命令。

---

## 9. 会话与身份归属

- 成员会话 `session_id = member_agent_id`，`parent_session_id = leader_session`，`agent = "teammate"`；由成员宿主创建（`CreateSessionParams.session_id` 显式给出），leader 不预先建会话——避免"两次建同一会话"的竞态。
- `AgentOptions` 的四个身份 `extras`（`codeagent.team.name` / `.member` / `.color` / `.role`）与进程内成员逐字段一致，`agent_type = teammate`、`source = team`；身份在成员存活期内不可变。
- `session-meta` 归属指针 `(plugin_name = "codeagent.team", name = "membership")` 由 **leader** 在派生成功后写（宿主不写），值仍是六键 `MembershipPointer`；成员宿主不依赖它工作。
- 成员的 `cwd` 本期等于 leader 的 cwd；`session-worktree` 隔离另行设计，接入前不建副本。

---

## 10. 租约与存活判定

### 10.1 文件与字段

`members/<member_id>/lease.json`（成员宿主单写者；临时文件 + `rename` 原子替换；leader 只读）：

| 字段 | 语义 | 更新者 | 用途 |
|---|---|---|---|
| `attempt` | 执行代次 | 心跳任务启动时写一次 | 与任务 `attempt` 对齐，旧代次不得冒充新代次 |
| `renewed_at` / `expires_at` | 进程存活：每 15s 续 `expires_at = now + 3 × 15s` | 心跳任务 | 过期 ⇒ 进程死/被挂起 |
| `phase` | 循环阶段（`spawning`/`querying`/`tool_running`/`idle`/`terminating`/`crashed`） | 主循环更新、心跳任务写出 | 选哪一档阈值 |
| `progress_seq` / `last_progress_at` | 循环进展：只在 `TurnStart` / `After{tool_calls}` / `TurnEnd` 推进 | 主循环更新、心跳任务写出 | **判死主依据**（与 in-process 同口径） |
| `pid` / `boot_id` | 进程身份；`boot_id` 防机器重启后的 pid 复用 | 启动时写一次 | 交叉验证 |
| `pane_id` | tmux pane 标识（iTerm2 可空） | 启动后写一次 | 精确关闭 |
| `backend` | `tmux` / `iterm2` | 启动时写一次 | 终止策略分发 |

**loop 不直接写文件**：主循环只更新进程内原子量，由心跳任务每 15s 合并写出——既保证单写者，又让"进程活着"与"循环在动"可分别判断。

### 10.2 leader 侧判定

leader 巡检时按成员 `backend` 分流：

- `InProcess`：沿用 `team/liveness.rs` 的运行时快照判定（不变）。
- `Tmux` / `Iterm2`：读租约 → 得到 `(phase, progress_seq, last_progress_at, expires_at, pid, boot_id)`，交给租约判定函数。判定规则与阈值表完全复用第 05 节：

1. `phase = crashed` → 立即判死；
2. `expires_at <= now`、或 `pid` 不存在、或 `boot_id` 变化 → 按进程级判死，不等阈值；
3. `now - last_progress_at` 超过该 `phase` 阈值 → 30 秒缓冲，缓冲内 `progress_seq` 推进即撤销；
4. `phase = idle` 永不判死（安静是正常态）；
5. 租约读失败或 JSON 损坏 → **不判死**，记 `WARN` 并等下一轮（读不到 ≠ 成员死了；与"档案损坏保留原件"同一原则）。

判死后的动作与进程内一致：`abort`（成员侧先自愈）→ `SIGTERM` → 5s → `SIGKILL`（进程树），然后走名册 / 上下文附件 / 任务三处收敛。

### 10.3 成员侧自愈

成员宿主自己的 supervisor 在 `progress_seq` 停滞超阈值 + 缓冲时，先 `abort` 自己的当前轮、把 `phase` 写 `crashed` 并上报 `outbox`；只有进程本身不响应才由 leader 强杀。两层判死的原因见 05 §4.1.2：只看文件新鲜度会把"进程活着但循环死锁"当成健康。

---

## 11. 结算与唤醒

成员宿主每轮结束写 `outbox/<round>.json`：

| 字段 | 说明 |
|---|---|
| `round` | 轮次序号（宿主本地单调递增） |
| `outcome` | `completed` / `failed` / `stopped` |
| `failure_reason` | 失败时的稳定原因（不含上游自由文本与路径） |
| `summary` | 本轮摘要（保尾截断到 8,000 字符，与通知预算同口径） |
| `task_id` | 登记的任务编号（无任务时为空） |

leader 侧巡检（15s/30s 或 `check_heartbeat`）发现新 outbox 文件后：

1. 以 CAS 把名册状态迁到 `idle`（与进程内 `mark_idle` 同一实现）；
2. 追加一条 `idle_report` 到 leader 邮箱（发送者 = 成员名，单写者）；
3. 按现有唤醒规则尝试 `run_agent(leader, steer = true)`，`QueueFull` 降级为不唤醒；
4. 记录已结算的 `(member, round)`，重复读取幂等。

**为什么不让成员宿主直接写档案与邮箱**：档案是单写者事实源；两条路径都能写档案就必须引入跨进程锁与 CAS 重试，而"结果文件 + leader 结算"把跨进程写收敛成"成员只写自己目录、leader 只写共享事实"，与既有单写者模型一致。

---

## 12. 关闭、终止与回收

### 12.1 协商关闭

`shutdown_member` 对分屏成员：

1. 名册置 `shutdown_requested`，追加 `close_request` 到 `control.jsonl`（同时写邮箱，供成员模型在下一轮看到）；
2. 等当前轮自然结束（`wait` 以租约 `phase` 离开 `querying`/`tool_running` 为界，上限按 `terminating` 阈值 + 缓冲）；
3. 收到成员的 `close_rejection` 则恢复 `running` 并返回拒绝结果；
4. 超时进入强制终止（12.2）。

### 12.2 强制终止

1. 追加 `terminate` 命令（给成员一次自愈机会）；
2. 5s 内未退出 → 经 `SubprocessExecutor` 对 `pid` 发 `SIGTERM`（Unix）/ `taskkill`（Windows 不支持分屏，不涉及）；
3. 再 5s → `SIGKILL`（进程树）；
4. 关闭 pane（`tmux kill-pane -t <pane_id>` / iTerm2 关闭对应会话）；
5. 名册 `terminated`、任务 `stop`、发 `team.member.terminated`，删除租约与 outbox（保留最近一轮结果供诊断，按保留策略归档）。

### 12.3 孤儿回收

现有四条件里的"无活跃成员"对分屏成员扩展为：

- 租约 `expires_at` 已过期且 `pid` 不存在 / `boot_id` 变化，**且** `progress_seq` 超过 `spawning` 阈值 + 缓冲没有推进；
- 或成员目录里没有租约、只有 spec（宿主从未启动成功）；
- 仍要求档案可解析、不属于当前会话、超过保留期；三条不满足时留待处理并记录原因，**宁可留下残留也不误删**。

回收前先按 12.2 尝试终止 pane，确认进程树不存在后才删目录；`remove_team_dir` 的"团队名必须是单段路径"校验继续生效。

---

## 13. 审批与沙箱事件（本期边界）

分屏成员进程内的审批由它自己的装配提出，leader 进程无法直接回复。本期按**非交互语义**收敛：

- 成员宿主的启动模式是"非交互"，`tool.execute.ask` 的 `Ask` 按"无应答 = 拒绝"收敛（与 `-p` 的既有语义一致），不挂起等待 leader；
- 成员的权限模式取 spec 里的 `permission_mode`（缺省沿用 leader 模式），路径白名单与工具面照旧由 `AgentOptions.tool_policy` 裁剪；
- 强制计划（`force_plan`）下成员只授予规划能力，计划审批本轮**不支持**跨进程回传：成员产出计划后按文本汇报给 leader，由 leader 决定是否派下一轮（这一条是明确的降级，不写成"已支持"）。

跨进程审批回传（`team.permission_request` / `response` 经控制通道双向）列为后续批次，见第 19 节。

---

## 14. 错误与降级语义

| 场景 | 错误/行为 |
|---|---|
| 显式 `tmux` 但无 tmux | `UnsupportedRuntime { location: "tmux", hint: "install tmux and restart inside a tmux session" }` |
| 显式 `iterm2` 但非 macOS / iTerm2 不在 | `UnsupportedRuntime { location: "iterm2", hint: "iTerm2 split panes require macOS with iTerm2 running" }` |
| `auto` 但无分屏能力 | `InProcess` + 本会话降级标记 + 一条 `WARN`；**不是**错误（面向用户的通知 S2 接入） |
| 非法 `teammateMode` | `InvalidMode { mode }` |
| 启动器失败（pane 建不出来） | `Runtime { detail }`，成员行撤回；不做"降级成进程内"的静默替换 |
| 租约读失败 | 不判死，`WARN` + 下轮重试 |
| 成员进程退出但没写最后租约 | `expires_at` 过期 + `pid` 不存在 ⇒ 判死（延时上界 3 × 15s） |

---

## 15. 数据模型与落盘

```
{config_home}/teams/<team>/
├── team.json                     # 名册（leader 单写者）
├── mailbox/<recipient>/<sender>.jsonl
└── members/<member_id>/
    ├── spec.json                 # 启动规格（leader 写一次）
    ├── control.jsonl             # 控制期刊（leader 追加）
    ├── lease.json                # 租约（宿主单写者，原子替换）
    └── outbox/<round>.json       # 轮次结果（宿主单写者）
```

`TeamManifest.members[]` 增补（**本轮未落地**，属于 S3；全部应带缺省值以兼容旧档案）：

| 字段 | 说明 |
|---|---|
| `backend` | 已有字段，开始出现 `tmux` / `iterm2` |
| `pane_id` | 终端页标识；iTerm2 可为空 |
| `member_pid` | 宿主进程号；仅诊断与终止用，不参与判死主判据 |

`TeamPaths` 增加 `member_dir` / `spec_path` / `control_path` / `lease_path` / `outbox_dir` 五个纯路径方法（**本轮已落地**）；它们与现有 `team_dir` / `mailbox_dir` 一样只在 `debug_assert` 里校验名字段，`std::fs` 的调用点数量不增加（落盘仍走 `FileStore` / `StorageService`）。


---

## 16. 事件与可观测性

- 事件沿用既有 13 类里的 `team.member.status.changed` / `team.member.mode.changed` / `team.member.terminated` / `team.deleted`；不新增事件类型。分屏形态只在载荷的 `backend` 字段上体现（该字段已在契约里）。
- 日志固定一句话 + 属性：`member backend`、`phase`、`degrade reason`、`stale_for_ms`、`pane backend`；**不记录** pane 命令全文、本机绝对路径、成员 prompt 与模型输出。
- 指标沿用第 14 节口径：成员存活状态按后端分标签；租约读取失败单独计数。

---

## 17. 兼容性与安全

- Windows 没有 tmux / iTerm2：`auto` 恒落进程内（降级原因 `no_host`），显式请求按 14 节拒绝；in-process 路径无平台条件编译，行为与今天一致。
- iTerm2 仅 macOS；Linux/macOS 的 tmux 形态共用同一套命令构造。
- 成员目录落在 `{config_home}/teams` 下，已在权限插件的系统白名单 `SystemWhitelistEntry::TeamsDir` 内；租约与控制期刊不需要额外的放宽。
- 命令参数一律 argv 传递；iTerm2 的 shell 文本按单引号规则转义并有单测钉住。
- 软链与路径逃逸：成员目录名（`member_id`）由 UUID 生成，不接受外部输入；邮箱名与团队名的单段校验沿用现状。

---

## 18. 测试设计

| 层 | 用例 | 断言 |
|---|---|---|
| `select_backend` 纯函数 | auto × 6 分支、显式 × 4 取值、已降级标记 | 后端与降级原因；显式请求永不降级 |
| 探测快照 | 非交互、inside tmux、macOS+iTerm2、无任何能力、Windows | 选择结果与 `hint` 文案 |
| 启动器命令构造 | tmux 内外两种、iTerm2 转义（引号/反斜杠/换行/`;`） | argv 逐项相等、无 shell 拼接 |
| 启动器失败 | 程序不存在、pane 建不出来 | 返回 `Runtime`，成员行撤回 |
| 租约判定 | 过期、pid 消失、boot_id 变化、progress 停滞（阈值整点边界）、idle 不判死、读失败、损坏 JSON | 判定与 `stale_for_ms`；边界值严格大于 |
| 结算 | outbox 新文件、重复读取、leader 唤醒降级 | 邮箱恰好一条 idle_report、幂等 |
| 关闭/终止 | 协商拒绝、超时升级、terminate 后不再消费命令 | 状态迁移与最终 `terminated` |
| 回收 | 过期租约 + 超保留期、活跃团队、spec 无租约 | 只删该删的，其余留待处理 |

集成用例用临时目录 + 记录型启动器/子进程执行器，不真的启动 tmux；真机验证（tmux 内分屏、iTerm2 分屏、崩溃后判死）作为人工验收项列在第 19 节。

---

## 19. 分批交付

| 批次 | 内容 | 验收 | 状态 |
|---|---|---|---|
| S1 基础层 | ① 契约：`RuntimeBackend` 三个取值、`UnsupportedRuntime.hint`、`CreateTeamRequest.teammate_mode`；② `TeamPaths` 五条成员路径；③ `teammateMode` 字符串解析（四取值、两种 `in_process` 写法、非法值原样拒绝）+ `TeamCreate` 可选入参与团队级模式缓存；④ 探测快照 + `auto` 决策纯函数（六分支 + 宿主未配置短路 + 显式请求、`hint`）；⑤ 启动器 argv / AppleScript 构造、`PaneLauncher` 端口与 `SubprocessPaneLauncher`；⑥ 租约模型、字段缺省兼容与 `evaluate_lease` 判定；⑦ 协调器：降级状态跨派生保留、解析结果回传、`tmux`/`iterm2` 结果在成员宿主接通前显式拒绝 | 用例全绿（391 单元 + 集成）；`cargo check -p codeagent-plugin-agent-coordination -p agent-coordination-contracts --all-targets` 通过 | **本轮交付** |
| S1 未接 | 宿主注入的默认 `teammateMode`（企业 settings）、面向用户的降级通知、`tmux_available` 的真实探测、`Member.pane_id` / `member_pid` 字段、巡检结算与回收扩写 | 与各自批次一起做 | 未落地 |
| S2 成员宿主 | `--team-member <spec>` 启动模式、会话创建/恢复（`CreateSessionParams.session_id`）、身份装配、轮次循环、控制期刊消费、租约心跳、outbox 写入 | 真机：tmux 分屏里成员跑完一轮，leader 侧读到 outbox | 未落地 |
| S3 端到端 | 派生走分屏、巡检结算（outbox → `mark_idle` → 邮箱 → 唤醒）、协商关闭与强制终止、孤儿回收扩展、真机崩溃判死 | tmux 内分屏 + 外部 tmux + iTerm2 三条路径的人工验收 | 未落地 |
| S4 后续 | 跨进程审批回传、成员工作副本隔离、计划审批跨进程、`teammateMode` 接入企业 settings | —— | 未落地 |

**本轮明确不写成"已实现"的能力**：成员宿主进程本身、端到端分屏成员执行、跨进程审批回传、工作副本隔离。S1 落地后，显式 `tmux` / `iterm2` 请求仍按"这一版没有成员宿主"拒绝并给出 `hint`（装配传 `host_configured = false`），直到 S2/S3 接通；这是有意的边界，避免把"基础设施"说成"能用"。

### 19.1 本轮落地位置

| 文件 | 内容 |
|---|---|
| `crates/core/contracts/agent-coordination-contracts/src/team/type.rs` | `RuntimeBackend::{Tmux, Iterm2}`、`CreateTeamRequest.teammate_mode` |
| `crates/core/contracts/agent-coordination-contracts/src/error.rs` | `UnsupportedRuntime.hint` |
| `crates/core/plugins/.../agent-coordination/src/team/mode.rs` | `parse_teammate_mode` / `teammate_mode_name` / 默认模式 |
| `.../src/team/probe.rs` | `HostEnvironment`、`RuntimeProbe`、`select_backend`、降级原因、`hint` |
| `.../src/team/location.rs` | `ProbingLocation`（`auto` 决策 + 显式拒绝 + 降级原因回传） |
| `.../src/team/launch.rs` | tmux argv / 会话名、iTerm2 AppleScript、`PaneLauncher` 与子进程实现 |
| `.../src/team/lease.rs` | `MemberLease`、`LeaseReport`、`evaluate_lease` |
| `.../src/team/types.rs` | `TeamPaths::{member_dir, spec_path, control_path, lease_path, outbox_dir}` |
| `.../src/team/mod.rs` | 模式与降级状态的团队级缓存、解析结果到 `TeamBackend` 的映射、成员宿主未接通时的显式拒绝 |
| `.../src/tools/team_tools.rs` | `TeamCreate.teammate_mode` 入参、schema 与取值校验 |
| `.../src/plugin.rs` | 装配期探测快照（启动方式 + `TMUX` / `TERM_PROGRAM`）、`host_configured = false` |
| `.../tests/unit/team/{mode,probe,lease,launch,location}/tests.rs` | 上表各层的用例 |

