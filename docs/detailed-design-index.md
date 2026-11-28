# CodeAgent 编码前详细设计索引

本文汇总编码前必须评审和冻结的详细设计文档、依赖关系、产物位置和验收标准。架构决策以 [架构与治理](architecture-and-governance.md) 中的 ADR-001 至 ADR-113 为准。

## 详细设计文档

| 文档 | 覆盖范围 | 编码前状态 |
|---|---|---|
| [详细设计与接口契约](detailed-design-and-contracts.md) | 总体详细设计、数据模型、状态机、SQLite 基线、配置和代码模块 | 基线已形成，需与下列专门文档合并评审 |
| [接口与协议详细设计](detailed-design-contracts-protocols.md) | Rust Trait、DTO、HTTP、WebSocket、SSE、Protobuf、JSON Schema、认证和协议时序 | 可评审 |
| [持久化详细设计](detailed-design-persistence-recovery.md) | SQLite DDL、事务、事件、快照、WAL、恢复、FTS5、附件和审计 | 可评审 |
| [插件、安全与运维详细设计](detailed-design-plugin-security-operations.md) | Manifest、签名、Plugin Manager、Worker/WASM、升级、Policy、权限、运维和测试 | 可评审 |
| [插件运行时架构](plugin-runtime-architecture.md) | Cordis Plugin、Fiber、Service、Event、Effect、generation 和清理语义 | 自研 `cordis-rs` 主设计，包含 Rust API、生命周期和并发约束 |

当前目录与生产依赖边界见[插件目录与依赖边界](plugin-boundaries.md)。

## 代码模块与设计组件映射

下表用于避免逻辑组件、Workspace Crate 和规划模块之间出现名称漂移。

| 设计逻辑组件 | 当前或规划代码模块 | 状态 |
|---|---|---|
| 公共契约 | `core-contracts`、`core-services`、[`contracts/schemas/codeagent/v1`](../contracts/schemas/README.md) | 已实现 Rust DTO、事件和错误基线，已提供公共及客户端 JSON Schema |
| Agent Loop | `codeagent-plugin-agent-runtime`、当前 `core-bootstrap` 的 Kernel Service | `codeagent-plugin-agent-runtime` 提供 `KernelPlugin` 和可独立运行的执行核心 |
| 应用协调 | `codeagent-plugin-agent-runtime` 与当前服务端装配 | Session、串行 Turn、持久接纳与恢复。目标由应用编排插件选择实现并固定 Turn 能力绑定 |
| Capability Gateway | `codeagent-plugin-authorization-and-approval` | 已实现权限范围绑定、审批过期与权限变更失效 |
| 持久化服务 | `codeagent-plugin-session-management` | 原子持久状态、有界只读连接、内嵌 SQLx 迁移、快照和连续 WAL 恢复 |
| Plugin Manager | `codeagent-plugin-extension-management` | 内建 `PluginManagerPlugin` 发布管理服务，生产使用挂载服务校验与装配签名路由 |
| Plugin Host | `codeagent-plugin-sandbox-isolation` + `codeagent-plugin-sandbox-isolation` + `codeagent-plugin-sandbox-isolation` | 已验签 Worker 的本机隔离启动、握手及健康探测，Core Wasm 和受限 WASI 组件运行 |
| Worker 协议 | `external-wire`、[`contracts/proto/`](../contracts/proto/README.md) | `prost`/`tonic` 生成代码与版本化描述符 |
| Recovery Coordinator | `codeagent-plugin-agent-runtime` | 可写服务挂载 `RecoveryService` 执行启动恢复。独立的 `RecoveryEvidenceService` 提供只读诊断 |
| Server Edge | `codeagent-plugin-sdk-integration` 与 `core-bootstrap` 协议适配 | `EdgePlugin` 托管回环监听、代次接纳和停机。Axum 路由、中间件和处理器负责凭据、Origin、限流、HTTP/SSE/WebSocket 及运维入口 |
| Cordis Runtime | `crates/cordis/cordis-rs/` | 已实现自研运行时，服务端直接接入 |
| Profile 配置 | `codeagent-plugin-configuration-and-feature-flags` | 严格 YAML、分层覆盖、配置快照、变更分级与回滚 |
| 本机模型 Provider | `codeagent-plugin-model-providers` | 已实现回环 OpenAI-compatible 文本 Provider，默认非流式，可按端点配置启用 SSE |
| Provider 扩展 | `agent-plugins-provider-*` | 每个供应商实现独立 Crate，按公共 Provider Trait 接入 |
| Tool 插件 | `codeagent-plugin-tool-execution` | 生产通过 `ToolGatewayPlugin` 发布受控调用契约，工具目录可作为独立 Service 组合 |
| Memory / Retrieval 插件 | `codeagent-plugin-memory-management` | 由 `MemoryService` 接入生产，默认使用 SQLite FTS5 Unicode61 生成有预算限制的记忆候选，动态 `memory.rank` 扩展排序 |
| Policy 规则插件 | `codeagent-plugin-security-checks` | 可信 Rust 启动器可通过 `LocalService::open_with_policy_rules` 显式装配。默认发行入口未启用规则包，最终权限门禁由 Gateway 执行 |
| Policy / Capability Gateway | `codeagent-plugin-authorization-and-approval`、`crates/core/contracts/core-services` 的 Policy Service | 审批和托管副作用共享 Cordis 发布的权限、风险和审批门禁。Fiber 退出后旧句柄停止接纳授权 |
| Storage 插件 | `codeagent-plugin-session-management` | 已实现可信 SQLite Storage，包含事件、快照、备份、恢复和 FTS5 |
| Storage 扩展 | `agent-plugins-storage-*` | 规划 Crate，必须实现一致的 Storage Trait 和恢复语义 |
| 分支与对话上下文 | `codeagent-plugin-session-management`、`core-bootstrap`、`codeagent-plugin-agent-runtime` | Session 分支创建、同分支多轮上下文和分支绑定幂等 |
| 审批检查点与决定 | `codeagent-plugin-agent-runtime`、`core-bootstrap`、`codeagent-plugin-session-management` | 签名检查点、HTTP 决定持久化、绑定和过期复核、单次消费及后台自动续跑 |
| 浏览器引导与凭据 | `core-bootstrap`、`codeagent-plugin-session-management`、`clients/web` | Web 工作台兑换一次性连接码，浏览器在认证写请求中附带 CSRF proof |
| Client SDK 与消费端 | [`core-sdk`](../crates/core/contracts/core-sdk/README.md)、[`agent-client-tui`](../clients/tui/README.md)、`clients/web` | 已提供本机 SDK、命令行、逐行 TUI 和 Web 工作台 |
| 本机凭据 | `agent-local-credentials` | CLI/TUI 与服务端共用本机系统凭据库适配 |
| Desktop、Welink、Pet 消费端 | `clients/desktop`、`clients/welink`、`clients/pet`（规划目录） | 后续版本实现，接入契约和能力要求见[客户端与交互](client-and-interaction.md) |

其中 `agent-plugin-host`、Capability Gateway 和 Recovery Coordinator 是逻辑组件名称。
模块目录与职责见 [开发视图](codeagent-architecture.md#372-开发视图)。逻辑组件拆分时同步更新本索引、开发视图与代码模块表。

服务端在接收请求前恢复 SQLite 队列。在运行过程、每日备份和正常停机时生成快照。配置本机文本模型后，调度器领取已接纳的活动 Turn，并原子提交助手结果、Turn 终态及后继执行槽。多轮上下文、分支隔离、签名审批检查点、浏览器引导和设备令牌已接入本机路径。

本机监听入口验证 Bearer、Host 和 Origin。设备注册由受信任启动器通过进程内凭据服务完成，浏览器通过一次性 Bootstrap nonce 换取短期令牌并使用 CSRF proof。两个 Session 查询入口共用持久状态、已验证快照及消费端续订游标。WebSocket 控制命令已接入提交、取消和版本冲突响应。JSON Schema 描述设计契约，当前线上 DTO 的差异见注册表说明。

CLI 可离线安装本地签名 ZIP，运行中的服务提供插件清单。可替换原生 Worker 可通过 HTTP、SDK、CLI 和 Web 二次确认升级、回滚或停用。切流前持久记录操作意图，候选握手、签名验证和健康探测通过后才能发布新选择。Turn 调度可按 Profile 启用有界的记忆检索，Web 工作台可兑换一次性连接码。Session 支持版本化归档与恢复。

可替换 WASI 文本工具和记忆排序组件共享在线管理入口和持久选版。原生 Worker 的业务接纳使用错误率和时延熔断，恢复只使用专用健康探测。原生控制 Worker 支持从已有宿主快照迁移有界状态，运行时发布前核对候选 Schema、选版和 SQLite 审计。

WASI 生产装配按精确签名包累计错误率和 P95。同包多能力共享窗口，冷却后使用合成输入复探。宿主忙导致探测延期，已实际执行的来宾失败会重新冷却。

会话所有者可通过 HTTP、SDK 和 TUI 或 Web 查看并响应运行时审批。会话目录通过 HTTP、SDK 和 CLI 分页查询。

主库损坏时，服务可使用已验证的全量备份进入只读维护。Web 状态面板、SDK 和 CLI 可查询备份时间及会话恢复位置，可信启动器可通过二次确认发起手动全量备份。启动恢复事务将已发起且无法确认结果的副作用写入 `OutcomeUnknown` 并保留对账执行槽。

可信启动器也可通过二次确认进入人工维护。写入排空、Turn 暂停及维护快照完成后，服务保持该阶段并支持跨重启恢复。退出先检查已配置组件、事件尾部和备份。HTTP、SDK、CLI 和 SQLite 使用同一持久修订及确认重放语义。

可信启动器可显式启用签名 Worker 和受限 WASI 能力。原生 Worker 通过隔离启动、IPC 对端校验和健康探测后就绪，支持有界的一元或流式只读文本工具、使用内核模型请求格式的非流式文本 Provider、签名的 `executor.save_note` 产物驱动，以及受管一元 `memory.rank`。WASI 支持固定文本操作和记忆排序。排序只处理按当前权限过滤后的 FTS5 候选，失败时保留原 FTS5 顺序。回环模型可配置一个记忆排序插件。Worker 文本 Provider 与本机回环模型、WASI 工具和两种记忆排序绑定互斥。

本机回环模型支持高风险产物写入的审批续跑。审批窗口过期时，受信任启动器或持有专用本机审批凭据的操作者可以在原 Turn 总时限内重新申请，保留已完成步骤和预算。副作用协调器提供 Provider、Tool 和 Executor 共用契约，生产驱动覆盖内建产物写入和 Worker 确认后的宿主产物写入。宿主先持久提交绑定审批的调用意图，再发布文件，并用独立摘要证据对账。缺少证明的调用继续等待人工处理。

可写主库定期采集 WAL，并在停机排空后封存。轮换验证前一代末态与后一代基线，主库损坏时选择最新可验证的恢复点。备份状态可以显示未覆盖事件的时间范围，证据不足时保留未知状态。附件清理在可写服务运行期间有界执行，处理中断后可恢复。每次升级已有数据库前保存可独立恢复的镜像和原始 SQLite 文件。

HTTP、Rust SDK 和 Web 支持对符合条件的会话执行两步删除。服务核对主体、当前版本及短期令牌，确认后删除主库正文、事件和索引，解除附件引用并关闭已有订阅。具备可核验发布证据的托管产物进入持久回收队列。恢复过程过滤仍包含受删除护栏保护会话的候选备份，历史备份文件按独立保留策略清理。后台按 90 天策略分批清理过期审计，仍被活动审批或托管产物引用的证据继续保留。

服务端提供 Windows 用户任务、Linux 用户级 systemd 和 macOS LaunchAgent 的安装、启停、状态和卸载入口。托管安装可携带已有 YAML Profile、无认证回环模型及显式签名插件选项。Desktop、Welink、Pet 已列入上表的后续版本范围。

会话所有者可通过 HTTP、Rust SDK、CLI 和 Web 二次确认后下载短期 ZIP。可信启动器可在 Web 状态面板提交排空请求。服务默认输出本机结构化日志，配置 OTLP 端点后可导出日志、指标和链路。同一次 Turn 派发的模型和受控插件调用共用 Trace。

显式启用的回环模型 SSE 会发送限定当前执行版本和增量索引的 Token，内核同时发布结构化工具进度。SSE 与 WebSocket 交付实时信号，SQLite 只保存完成或失败等领域事实。Web 将连续增量作为临时预览。

标记为热更新的 Profile 字段可在本机原生管理路径中预览、确认、持久发布与回滚。服务端实时应用限流及 Worker、WASI 健康策略，接纳的任务核对原 Profile 快照。Web 和 TUI 可显示和确认持久通知，确认重放不触发业务动作，只读维护警告由服务状态接口提供。

Worker 运行视图提供宿主观察到的可用状态、健康窗口和熔断状态。签名 Worker 支持由宿主持久化的有状态文本工具，状态、活动代次与调用回执一同核验。有状态 Worker 在线升级迁移当前状态，回滚选择上一签名包保留的状态，停用保留用于后续验证和启用的状态数据。

托管服务提供系统通知投递记录，维护服务通过独立告警记录保存确认回执。新建 Session 从同一事务中的有效 Profile 计算到期时间。交付流程提供服务端原生包和签名插件 ZIP 的构建、验签及安装冒烟检查。Windows 已运行签名 Worker 和交付冒烟用例。Linux 与 macOS 已配置原生 CI，实际 Worker 隔离和系统服务注册仍需平台执行结果。

发行工作流增加 RustSec 漏洞检查和 Cargo.lock 许可证报告。恢复演练工作流按月和关键路径变更运行，连续 WAL 夹具记录只读恢复耗时、恢复游标和丢失事实数。诊断包生成、Web 下载和 CLI 保存已通过真实回环测试。原生发行冒烟包含诊断包生成和摘要核验。

认证后的状态面板可查询 Cordis Fiber 状态、全局活动 Turn、等待队列、SQLite 逻辑页用量、会话保留截止、自动备份保留期及最近一次备份恢复耗时。插件工具支持逐版本认证和复认证，发行另有依赖审查及签名相邻制品验证入口。容量工作流覆盖流式事件、Session 调度、SQLite 写入和签名 Worker 的蓝绿切换。

原生管理入口支持在线轮换回环模型密钥，密钥值存入系统凭据库。新接纳的 Turn 固定当前版本，已接纳的 Turn 保留原版本。发布失败、精确版本缺失、重启和回执重放均有专项回归。

Web 工作台支持手动全量备份、组件健康检查和当前短期凭据注销。注销提交后，已打开的 SSE 和 WebSocket 连接按持久授权重新核验。WebSocket 复用 HTTP 审批事务，支持同 Session 的显式重订与快照回执。HTTP 和 WebSocket 拒绝满队列时返回生效容量。WASI 运行视图给出签名包的资源超限观测。

Web 与 TUI 可分页查看当前会话已经发布的托管文本产物。Web 支持纯文本预览和单文件下载，服务核对归属、审批证据与内容摘要。TUI 断线后重新认证并先获取会话快照，再使用持久游标续订。断线前的临时 Token 与工具进度不进入新连接的回放。Web 可对当前工作台已投影的普通暂停或符合条件的失败 Turn 发起版本化恢复。

已提交的领域事件通过迁移 `026` 设置持久快照检查任务。分支创建和仍在执行的模型调用均可越过阈值并生成在线快照。迁移 `027` 记录事件已提交位置和 Session 恢复修订。已确认的会话事件异常由该 Session 的门禁拦住，可信本机运维可在离线修复后按修订复验。Web 与 TUI 显示会话隔离状态。运行中主库确认损坏、需要的存储空间耗尽或关键结构缺失时，全局状态进入维护并停止新的 Turn。普通 SQLite 写锁争用仍可重试原命令。

Web 插件管理从授权清单发现已验签、活动和已撤销的版本。通知导航保持原会话及版本边界，维护视图只提供继续诊断所需的读操作。原生 CLI 支持执行服务级主动健康检查，也可按插件标识筛选已返回的报告。

已兑码的 Web 设备优先使用会话绑定的单次票据建立只读 WebSocket。真实 Chrome 已验证订阅、同源 HTTP 写入和会话切换。TUI 可归档和恢复会话，并按服务显式重试标志处理审批命令。关闭内建产物工具后，服务仍能读取旧调用的独立发布证据并完成对账。相邻发行版本更换信任根时，验收脚本要求旧根授权精确制品转换。

原生 Worker 的运行状态和手动健康检查可返回宿主采集的 CPU 时间、驻留内存、暂存工件逻辑大小及在途调用数。SDK、CLI 和 Web 保留真实零值与缺失值的区别。可信原生操作者可只读查询签名和原 Turn 时限仍可验证的审批续期候选。Policy 自动允许或拒绝时，在返回决定前提交不含参数正文的审计。

Linux CI 增加 Testcontainers 外部回环模型任务，使用仓库内静态 `scratch` 夹具验证完整和中断流。本机已编译静态 Linux 工件，并在 Windows 上用同一份源代码编译的夹具确认两种模型流的持久结果。容器内执行仍待有可用 Docker 的主机验证。

运行主库故障使用独立 P1 告警代次。维护状态、普通写入停用和诊断入口在告警账本不可写时仍生效。运行中托管服务可以发布仅用于维护状态、告警读取和当前代次确认的短期凭据。设备撤销通知根据已提交审计提供固定脱敏的处置说明。

Worker 视图显示精确选中实例最近一次已分类故障。WASI 冷启动和在线切换共用签名包的限额与合成探测。健康主库启动时从已验签的离线安装收据补写安装审计，迁移 `028` 保存独立去重记录。连续 WAL 在活动归档代未切换时也检查保留窗口，清理前重新验证活动基线和保留的独立恢复点。

无状态受管 Worker 断连后优先使用仍可用的已验签旧版，随后才考虑一次同包冷却重启。宿主在创建 Worker 进程前检查必选依赖，运行和手动健康接口报告当前签名实例的装配结果。持久撤销在 Worker 和 WASI 派发前生效。OTLP 导出流式 Provider 首 Token 延迟、成功流输出速率及各传输的活动事件连接数。真实用户会话的原生系统服务验收需显式运行运维脚本。

可信原生启动器或持有托管专用凭据的原生客户端可紧急撤销精确签名包并收束该包的 Worker 或 WASI 调用。托管短期令牌仅授权该端点，主库故障时仍可鉴权。独立撤销证据先于主库投影，P0 信息经本机日志、通知收件箱和系统桌面投递展示。宿主文件发布与状态提议提交受同一精确包撤销门约束。OTLP 增加各传输累计连接建立数及 SQLite 写事务耗时。TUI 使用授权快照显示会话保留截止的 UTC 时间。

会话到期清理规则待确认。真实相邻版本运行证据取决于前一版正式签名制品。原生 CI、系统服务及硬件断电覆盖仍需对应环境执行。

## 依赖关系

```text
架构决策与 4+1 视图
        ↓
cordis-rs 生命周期、Service 与 Event 契约
        ↓
公共 DTO、Trait、Event Envelope 和 Protobuf
        ↓
SQLite DDL、事务、事件和恢复
        ↓
插件 Manifest、Manager、Host、Policy 和权限
        ↓
应用层流程、客户端接入、运维和测试实现
```

## 编码前必须冻结的产物

### 契约和协议

- `contracts/schemas/codeagent/v1/{common,plugin,worker,client}/` 下的 JSON Schema。
- `codeagent.v1.*` Protobuf 文件和 descriptor set。
- Rust `core-contracts` 中的 Trait、DTO、错误枚举和版本类型。
- `/api/v1` Endpoint、请求响应、幂等和错误状态码表。
- Durable Event 与 Transient Signal 的 Envelope 及游标语义。

### 数据和恢复

- SQLite 迁移从 `001_workspaces_devices` 到 `029_operator_maintenance`。生产启动使用内嵌 SQLx Migrator，校验已应用脚本摘要，并在更新已有数据库前发布升级前备份。
- SQLite 外键、索引、WAL、busy timeout 和连接池配置。
- Session、Turn、Invocation、Event、Snapshot、Checkpoint、Attachment 和 AuditRecord 字段。
- 快照阈值、备份保留、RPO、恢复状态和未知副作用对账规则。

### 插件和安全

- Manifest Schema、签名 canonical form、ZIP 校验和信任根。
- `KernelPlugin` 与能力注入边界，以及 `PluginManagerService`、Worker / WASI Host 和授权门禁契约。
- 插件安装、验证、启动、健康、排空、撤销、升级和回滚状态机。
- Policy 输入、审批 DTO、权限矩阵和安全参数覆盖规则。

### 流程和质量

- Submit Turn 与能力绑定、审批、恢复、蓝绿升级、删除和迁移失败时序图。
- Rust 单元、Tokio、协议、恢复、故障注入和容量基准测试矩阵。
- 发布包、签名插件包、Schema Registry、迁移脚本和诊断包校验清单。

## 交叉审查规则

- 持久事件只使用 Session 内 `sequence`，实时信号只使用连接内 `stream_sequence`。
- 所有写请求使用 `idempotency_key`，状态变更使用 `state_version`。
- 首版只支持回环 HTTP、WebSocket、SSE、本机执行器和本机 Worker IPC。
- Policy、SessionStore、TaskStateStore、EventStore、核心 Kernel 和签名校验使用可信内建 Rust 插件。
- 动态插件只允许 Manifest 声明的 Provider、Tool、Memory 和 Executor 能力。
- 任何外部副作用都必须先提交 Invocation Intent，结果未知时进入 `OutcomeUnknown` 和 `Reconcile` 或 `Suspended`。
- 任何安全参数只能被更严格的 Profile 覆盖。

## 评审结果记录

详细设计完成后，评审记录必须包含以下结果。

| 检查项 | 通过条件 |
|---|---|
| 契约 | Rust、JSON Schema、Protobuf、HTTP、WebSocket 和 SSE 字段语义一致 |
| 数据 | DDL、迁移、事务矩阵和持久化 Trait 一致 |
| 状态 | Session、Turn、Invocation、Plugin、Worker 和恢复状态可互相映射 |
| 安全 | 权限、审批、密钥、工作区、签名和隔离边界可验证 |
| 恢复 | 快照、WAL、事件回放、未知副作用和版本迁移有可执行流程 |
| 测试 | 每条关键架构约束都有契约、单元、集成或故障注入测试 |
| 格式 | 标题层级、链接、代码围栏、表格和 Mermaid 结构检查通过 |
