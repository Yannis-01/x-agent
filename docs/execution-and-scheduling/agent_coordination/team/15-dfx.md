# Agent协同 · Agent Team 设计：DFX

> 本文是 [Agent协同 · Agent Team（团队）设计](../team.md) 的一部分，包含原设计文档的第 3.1.6.8 节。各章内容原样保留，章节编号沿用拆分前的设计文档。

## 3.1.6.8 DFX 设计

> **实现状态**：✅ 团队侧已落地；性能数字是按新实现形态给出的**预算与验收口径**，不是实测结果。

| DFX 维度 | 设计要点 | 实现方式与取舍 |
|---|---|---|
| 性能 | 成员派发热路径 < 100ms | 热路径 = 校验（成员名、初始任务、模型三态、cwd、先出计划、工具范围）→ 档案内存更新 → 任务登记 → 建子会话与启动；不含模型推理。档案落盘是一次 KB 级单文件原子替换，其余预算留给会话创建与实例装配。不做同步网络等待（F-TC 性能规格） |
| 性能 | 团队档案读多写少 | 进程内用 `std::sync::RwLock`：读（名册、识别色、身份反查）走共享读，写（派生、退出、模式变更）走独占写。不引入第三方锁库 |
| 性能 | 档案落盘不排队重试 | 临时文件与目标同目录、刷盘、校验 `revision` 后原子替换；版本冲突时"重读 → 合并 → 重写"一次，仍冲突则返回错误交由调用方决定；读失败或损坏保留原件。不做多次退避重试——单写者语义下长重试只放大延迟 |
| 性能 | 邮箱写入无锁 | 每 (发送者, 收件人) 一个追加式分片（`seq` 单调）、单写者；收件人读游标与消息分片分离（游标只有收件人写），因此两侧都不需要文件锁，追加是顺序 I/O。读取按收件人目录 + 各分片游标增量进行，已读项不再出现 |
| 性能 | 成员创建只做轻量工作 | 同进程成员只做身份、命名、配色（按团队 8 色轮转）、任务登记与初始任务消息；分屏形态本期不做 |
| 性能 | 存活判定不产生额外开销 | 无活动 Run 不轮询；阶段由运行时状态与事件推导（`AgentRuntimeService::status`、`session.*`、`agent-runtime/loop-stage`），每 15 秒更新心跳与迭代进度、按阈值巡检，阈值判定使用单调时钟，只在阶段切换与超时到期时动作 |
| 性能 | 事件发布零阻塞 | Cordis 事件 `context.emit::<E>()` 是 fire-and-forget；发布失败只记 WARN，不阻塞、不重试、不落盘 |
| 可靠性 | panic 不传染调用方 | panic 在 worker 边界收敛为 `AgentError::WorkerFaulted` / `InstanceFaulted`，由团队映射为成员强制终止收尾（名册置终态、`stop(ctx, task_id, cancel_origin)`、发 `team.member.terminated`）；不使用 panic 捕获做兜底，也不使用 `unsafe` |
| 可靠性 | 终态唯一 | 成员任务终态只由提交方写，按 `task_id + attempt + revision` 比较更新；停止与完成并发时只有成功写入的终态能产生事件；取消意图建立后晚到的完成回调不得把同一代次改为成功 |
| 可靠性 | 邮箱不丢消息 | 追加写 + `seq` 单调；收件人不在场时下次工作时读到；读失败与"无新消息"必须区分；解析失败按"读失败"处理，不当作没有新消息（F-TC-09） |
| 可靠性 | 协商关闭不丢工作 | 成员接受关闭请求后不立即中断，等当前操作返回才终止；解散最多等 10 秒（每 500ms 检查），仍有活跃成员时返回名单（F-TC-14） |
| 可靠性 | 强制终止状态收敛 | 确认后端停止后四处一致：名册、上下文附件（`context/attachments`）、工作项绑定与任务、界面投影；存在待解绑任务时给出"部分收尾"状态，不宣称全部完成（F-TC-18） |
| 可靠性 | 孤儿回收不误删 | 只回收"能解析 + 非当前会话 + 无活跃分屏成员 + 超默认 7 天"的档案；无法确认时记录待处理；单个团队失败不影响其它（F-TC-19） |
| 可靠性 | 会话收尾与恢复 | 关闭会话撤销该会话的派发并使迟到结果失效；回退按父会话与分支边界取消；恢复时从档案重建身份、后端、权限与邮箱游标，存活后端先核验再重连（F-TC-19 / UC-TC-11） |
| 可靠性 | 事件丢失可恢复 | 事件不是事实源，档案与任务记录才是；界面可随时用 5 个 REST 接口重建视图（F-TC-21） |
| 安全 | 鉴权不在插件层 | 所有对外接口由 server 路由层统一鉴权，插件不做鉴权也不自建令牌校验 |
| 安全 | 权限判定不自建 | 成员每次工具调用走 `tool.execute.before` waterfall（`Allow` / `Deny` / `Ask`）；`Ask` 由 `permission-approval` 转成 `CreateAskRequest` 回流 leader，成员侧不存在"自动批准"（命令类安全分类器除外）（F-TC-15） |
| 安全 | 强制计划 | 强制计划时只授予规划能力，批准与计划版本绑定，批准后按真实权限模式重新装配 |
| 安全 | "始终允许"不改 leader 权限模式 | 通过 `AlwaysAuthorizationPlan` + 效果处理器（`settings_rule_grant` 写规则、`mode_grant` 切会话模式）实现；个人模式不被成员操作改写（F-TC-15） |
| 安全 | 团队级路径白名单 | 建队时把允许路径写成会话内允许规则；绝对/相对路径按"该目录下全量匹配"展开；成员能力按 leader 模式、路径白名单与团队授权裁剪 |
| 安全 | 身份来源可信 | 身份来自 `AgentOptions.extras`（冻结快照）+ session-meta 指针 + 团队档案；仅在可信宿主已证实会话拥有 leader 绑定时允许兼容补齐缺失身份，明确的未知成员返回身份未解析（F-TC-05） |
| 安全 | 审计留痕 | 单次允许、持久同类规则、拒绝、无答复四类分别记录；成员退出与模式变更由宿主审计记录，团队只发事件 |
| 安全 | 审批答复幂等 | 按请求 ID、发送者、目标与有效期匹配，首个有效答复生效；重复答复返回已有结果，不产生二次授权 |
| 安全 | 写接口不做幂等键 | 4 个写接口（`PUT` 模式、`POST` shutdown、`DELETE` 成员、`POST` 消息）是状态机迁移或追加语义：重复请求返回当前态或"已请求过"；消息允许同内容重复投递，由收件方按 FIFO 消费（F-TC-21） |
| 可维护性 | 服务槽与所有权 | `AgentCoordinationService`（`Service::NAME = "codeagent.agent.coordination"`）在 `src/plugin.rs` 的 `apply` 中 `context.provide`，注销走 `context.defer`；上游只经 `ServiceRef::call` / `call_async` 使用 |
| 可维护性 | 接口命名对齐 | 团队服务方法以契约 crate 的 `AgentTeam` 为准：`create_team` / `disband_team` / `list_teams` / `get_member_detail` / `create_member` / `send_message` / `set_member_modes` / `shutdown_member` / `terminate_member` |
| 可维护性 | 结构化错误 | `thiserror` 派生团队错误枚举，变体映射到 HTTP 三类（找不到 / 参数错误 / 服务端错误）与 `AgentError` 的 `WorkerFaulted` / `InstanceFaulted` / `AgentOptionsConflict` |
| 可维护性 | 测试覆盖与组织 | `tests/plugin.rs` 覆盖生命周期（`prepare` / `inject` / `apply` / 注销）；`tests/contract.rs` 覆盖 `Factory` 与所有权/服务槽代次；`tests/<snake_case>.rs` 覆盖端到端集成（必测场景见 §3.1.6.9 第 4 小节）；单元测试放 `tests/unit/team/<module>/tests.rs`，与 `src/team/<module>/` 同构，需访问私有项时在源模块用 `#[cfg(test)]` + `#[path]` 声明入口；共享夹具放 `tests/support/`、`tests/fixtures/`；`src/` 内不放测试，`python -B scripts/check_test_layout.py` 校验布局 |
| 可维护性 | 覆盖重点 | 档案并发读写与版本冲突、邮箱追加与已读 CAS、身份 `extras` 变更导致的 `AgentOptionsConflict`、阶段化超时与缓冲续命、审批状态机（含无答复降级为拒绝）、孤儿回收四条件、事件发射失败降级、任务终态与停止并发 |
| 可移植性 | 路径统一走文件抽象 | 所有路径经 `FileStore::resolve` / `stat` / `write_text` 处理，不自行拼分隔符、不做 UNC 特判；团队目录 `{config_home}/teams` 已在权限插件的系统白名单内 |
| 可移植性 | 平台分支只有一个 | `cfg(target_os)` 只用于分屏能力探测（tmux / iTerm2，**后置**）；in-process 路径无平台条件编译，Windows/Linux 行为一致 |
| 可移植性 | 依赖版本一致 | 全部依赖走工作区 `workspace = true` 与 `Cargo.lock` 锁定，不自建版本清单、不引入独立工作区 |
| 停机与退役 | 四种终止路径分别验收 | 根会话轮次取消、分支回退、会话关闭、插件退役分别测试；最长清理时间受各后端限制，未回收资源进入持久清单（合并设计 §2.8）；团队残留按单项失败隔离，不因一个团队失败中断整体清理 |

---

