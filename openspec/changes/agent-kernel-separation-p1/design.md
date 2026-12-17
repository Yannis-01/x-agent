# Design

## Context

依据 AgentDesign !250 的 `function_spec/内核/公共设计/agent_kernel/contract_and_delivery.md:47-69`、`:95-108`，将执行算法、事务存储、权限业务与产品展示分开。保留 !454 已有的门与回执语义，不以抽取为由丢弃已提交事实。

### 横切约定

策略: 翻译→重构
参考源: AgentDesign !250 `contract_and_delivery.md`；重构前 `agent-kernel/src/loop/driver.rs::LoopDriver`。

- 内核禁止依赖 Cordis、产品 AgentContext、数据库、HTTP、品牌或 cwd。
- 只有门返回的 permit 能传给工具执行；未知回执不自动重做。
- Ask 不阻塞 worker；稳定审批关联写入 Waiting，恢复重接原请求。
- EventSink 必须显式注入；先提交事实，再通知宿主投影。
- 旧扩展的产品状态只由宿主适配器持有，不能修改已提交事实。
- JSONL 是会话历史真值；RunStore 仍是独立事务账本。
- 不直接合并 master；Python 不在本轮交付。

### 知识路由

tags: []
routed_skills: []

本机缺少 rb-knowledge-routing 与 rustbot-pack dispatch 资源；依据本地源码、已裁决设计和可运行测试验证，不以缺失资源阻断。PB 图谱未作为行为依据。

## Goals / Non-Goals

交付独立纯内核、无框架协议、宿主权限与事件/扩展适配，验证恢复与旧生产入口。会话全量业务迁移和 Python 嵌入不作为此次纯内核抽取的实现内容，既有数据及兼容读取不得删除。

## Decisions

### 文件结构

| 文件 | 职责 | 依据 | 归属任务 |
| --- | --- | --- | --- |
| 契约仓 `agent-core-spec/src/agent_kernel` | 执行事实及纯端口 | `contract_and_delivery.md:47-69` | 1 |
| 契约仓 `core-contracts` / `agent-runtime-contracts` | 同类型兼容导出与框架槽 | `contract_and_delivery.md:95-108` | 1 |
| `crates/common/agent-core-kernel/src/loop` | 唯一执行、控制与恢复状态机 | 原 `agent-kernel/src/loop/driver.rs::LoopDriver` | 1 |
| `crates/common/agent-core-kernel/src/digest.rs` | 共享语义摘要 | 原 `agent-kernel/src/digest.rs::domain_digest` | 1 |
| `agent-kernel/src/plugin/kernel_adapters/tools.rs` | 工具准备、授权及审批重接 | `contract_and_delivery.md:57-69` | 1 |
| `agent-kernel/src/plugin/kernel_adapters/events.rs` | 提交后产品事件投影 | 原 `LoopDriver::publish` | 1 |
| `agent-kernel/src/plugin/kernel_adapters/hooks.rs` | 旧扩展协议映射 | 原 `LoopDriver::lifecycle_hook` / `phase_hook` | 1 |
| `agent-kernel/src/loop/kernel.rs` | 旧构造接口转接 | 原 `KernelPorts::required` | 1 |
| 清单、验收测试与现有生产回归 | 接线及验证 | 本文 Test Design | 1 |

### D1-1. 类型所有权

将既有执行事实和纯 DTO 移到协议叶子包；旧路径重导出，不能复制为同名新类型。共享 TurnId、SubjectId、ApprovalId、ModelRef 及取消通知沿同一方向归位，避免两套类型和框架反向依赖。Cordis 服务包装与旧权限/事件接口继续属于宿主兼容层。

### D1-2. 四端口与授权

工具端口准备返回冻结描述及 Ready / Denied / WaitingExternal / Aborted。宿主先完成裁决镜像，再返回 Ready；纯循环只记录结果、校验绑定、打开事务门并消费 permit。恢复时先重建准备并逐项比较冻结描述，继续既有审批，而非创建新请求。

### D1-3. 产品边界

持久事件端口接收 FactEnvelope。白名单事件投影和 journal 确认由宿主承接，失败不能回滚执行事实。扩展收到不可变事实快照，只可替换尚未发送的输入或显式停止；AgentContext、LoopPayload 和旧公开阶段通知由宿主构建。

### D1-4. 验证与发布

单个强耦合批次实现：类型抽取、循环和三个宿主适配器共享同一调用边界，不能分成互不修改契约的并行阶段。核心算法移位不重复实现。契约先提 PR；Core 默认分支依赖就绪后才能宣称无本地覆盖的 CI 通过。

### D1-5. 会话主转录的追加回执

会话存储把追加操作编号和条目写在同一行，带编号的写入在文件同步后返回回执。新进程从完整行恢复原修订和 UUID，在校验预期修订之前处理重复提交。文件尾部未完成的行不参与恢复。旧文件原样读取，子会话的主转录同样适用。旁链沿用进程内去重。克隆只复制条目，分支读取父会话基线。新会话只用自己的追加记录裁决重试。

转录端口沿用同一操作编号返回原回执的语义。输入内容与绑定冲突由接纳层校验。接纳层记录确认修订、事实导出和持久检查点分别在 2.5b、2.5c 交付。

## 默认终端宿主的资源边界

解析启动设置后，仅当启用 TUI、参数为空且没有私有启动配置时，CLI 使用当前线程 Tokio 运行时，保留计时器、I/O、信号及有界 blocking 池。此调用只挂载命令行宿主、命令框架、TUI 与登录命令适配；TUI 执行、resident 发现和子进程退出仍经过原插件接口。其他管理命令宿主不随这个只会执行 TUI 的调用常驻。缺少隐式 TUI 时原入口会改为 `--help`，仍装配完整命令目录；显式命令、standalone、私有启动配置与 Core 服务保留完整装配及原多线程运行时。通过选择边界单测、注册/退役测试及真实进程验证这条资源边界，Linux PSS 仍由 CI 实测验收，不因减少线程或插件数量推定达标。

## Risks / Trade-offs

旧扩展可能依赖 payload 的累积状态，必须用现有差分/生产测试验证。准备重建必须保持无交互且不启动副作用。基线存在格式及文档存量问题，验收按 CI 的新增判定执行；不修改限额或屏蔽检查。

## Test Design

### 测试策略

集成测试均放 tests/；纯依赖图、类型身份与序列化、独立嵌入、真实 SQLite 恢复和现有 CodeAgent 装配共同验收。

### Spec → Test 映射

| 行为 | 前置 | Test Function | Type | 期望值 |
| --- | --- | --- | --- | --- |
| 无产品框架依赖 | 仅构建纯内核 | `pure_kernel_dependency_boundary` | sdv | normal 依赖不含 Cordis/SQLite/axum/产品 crate；设计 `contract_and_delivery.md:99-101` |
| 四端口执行 | 无 cwd、无 AgentContext 的宿主注入四端口 | `embedded_host_executes_without_product_context` | sdv | 执行到唯一 Completed；同上 `:47-55` |
| 审批停泊与恢复 | 宿主准备返回 WaitingExternal 后重新装配 | 现有审批恢复套件及 `gated_preparation_reconnects_approval` | sdv | Pending 不执行；同关联恢复，批准后最多一次副作用；同上 `:59-69` |
| 旧入口映射 | CodeAgent 实际插件装配并注册旧扩展 | `sdv_legacy_waterfalls_observe_real_agent_context_through_facade` | sdv | 原 AgentContext、阶段与续推可观察；原生产测试作为 oracle |
| 门后未知 | 门已提交而可信回执缺失 | 原 sdv_loop / sqlite 故障套件 | sdv | 对账等待，不重做；设计 `contract_and_delivery.md:65-69` |

## Review Focus

- 两个路径的同名 ID 必须是同一 Rust 类型；由类型身份集成测试覆盖。
- 恢复前工具代次或参数变化必须拒绝执行；由准备重建和原门绑定测试覆盖。
- 已存在的 Pending 请求不能在恢复时变成拒绝或新审批；由审批恢复套件覆盖。
- 缺少产品上下文不能导致纯宿主丢失执行事件；由独立嵌入套件覆盖。
- 旧扩展结束后不能留下无界 payload 状态；由扩展回归及结束清理覆盖。
