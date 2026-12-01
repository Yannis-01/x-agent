# CodeAgent 插件、安全与运维详细设计

## 1. 文档范围

本文把插件运行时、动态插件管理、插件安全、升级恢复、策略审批、部署运维和测试门禁转换为编码前可评审的详细设计。首版边界为单用户本机服务、单服务端多消费端、SQLite、本机执行器、可信内建 Rust 插件、Wasmtime 和独立 Worker。

本文依赖以下稳定契约。

- Cordis 管理进程内 Plugin、Fiber、Service、Event 和 generation 资源。运行模块直接使用自研 `cordis-rs`。
- 应用层拥有 Turn、Session、恢复、审批和插件版本路由。
- `PluginManagerPlugin` 负责包、Manifest、签名、版本、路由和回滚。Worker / WASI Host 负责实例、隔离、健康与清理。
- Policy、SessionStore、TaskStateStore、EventStore、核心 Kernel 和签名校验首版只使用可信内建 Rust 插件。
- Worker 使用本机用户专属 IPC。WASM 使用 Wasmtime Host Adapter。

## 2. 组件和职责

| 组件 | 责任 | 权威状态 |
|---|---|---|
| `codeagent-plugin-extension-management` | 发现、安装、验证、依赖解析、路由、排空、撤销、升级和回滚。目标 `PluginManagerPlugin` 随服务端启动并发布管理和路由 Service | Plugin Catalog、Route Table、Health Window |
| `codeagent-plugin-sandbox-isolation` | 本机 Worker IPC、协议握手、调用、取消、健康和故障观测 | Worker 会话、调用状态 |
| `codeagent-plugin-sandbox-isolation` | Wasmtime 模块与组件装配、调用、资源限制和健康探测 | WASM / WASI 实例、资源状态 |
| `codeagent-plugin-sandbox-isolation` | 衔接受控执行调用，处理本机 Worker 进程创建、隔离资源、终止与回收 | 进程句柄、执行租约 |
| `cordis-rs` | 目标运行时直接托管可信内建插件，包括管理器和宿主 | Plugin / Fiber、Service、Event、代次资源 |
| Application Coordinator | Turn 固定插件版本、调用账本、恢复、审批和多端控制 | Session、Turn、Invocation Ledger |
| Capability Gateway | 统一执行鉴权、Schema 校验、Policy、预算、deadline、取消和审计 | Invocation Decision |
| Security Service | Secret 引用、令牌、签名信任根、审计脱敏 | Secret Reference、Audit Record |
| Operations Controller | 维护模式、备份、恢复、健康、告警和状态面板 | Maintenance State、Backup Report |

设计中的 `agent-plugin-host` 是逻辑职责名称，由 `codeagent-plugin-sandbox-isolation`、`codeagent-plugin-sandbox-isolation` 和 `codeagent-plugin-sandbox-isolation` 共同承担。当前 Worker 本机 IPC 使用版本化协议交互，WASM 和 WASI 能力由独立的 Wasmtime 宿主装配。

应用层不得直接修改 Cordis Registry。插件不得直接访问 SQLite、路由表或其他插件的私有状态。

## 3. 插件 Manifest

### 3.1 Manifest 字段

示例中的 `artifact_sha256` 是占位值，打包时须替换为实际工件 SHA-256 的 64 位十六进制字符串。签名包的运行形态为 `wasm` 或 `worker`，内建插件由服务端静态注册。

```yaml
manifest_version: 1
plugin_id: example.tool
plugin_version: 1.2.3
publisher_id: codeagent.local
key_id: release-key-2026-01
runtime_kind: wasm
target_platforms: [windows-x86_64]
host_api_range: ">=1.0.0 <2.0.0"
protocol_version: codeagent.v1.worker
capabilities:
  - type: tool
    name: filesystem.read
    service_version: 1
required_services: []
optional_services:
  - name: MemoryStore
    version_range: ">=1.0 <2.0"
conflicts: []
permissions:
  filesystem:
    read: [workspace]
    write: []
  network:
    allow: []
  process:
    spawn: false
  secrets: []
config_schema: schemas/codeagent/v1/plugin/example.tool/config.schema.json
state_schema: schemas/codeagent/v1/plugin/example.tool/state.schema.json
replace_policy: allowlisted
state_migration: supported
health_policy:
  window_seconds: 300
  error_rate_percent: 5
  p95_baseline_multiplier: 2
  cooldown_seconds: 60
resources:
  memory_bytes: 268435456
  fuel: 10000000
  concurrency: 4
  deadline_seconds: 60
artifact_sha256: "0000000000000000000000000000000000000000000000000000000000000000"
```

### 3.2 Manifest 校验

管理器按以下顺序校验 Manifest。

```text
YAML 解析 → 严格字段校验 → canonical form
→ Plugin ID/版本校验 → Host API/Protocol 校验
→ runtime_kind/平台校验 → 权限上限校验
→ 依赖/冲突/替换组解析 → 状态 Schema 校验
→ 签名摘要校验 → 生成 VerifiedPlugin
```

未知字段直接拒绝。Manifest 声明的权限只能作为上限申请，不能替代 Policy 授权。

### 3.3 包格式和签名

```text
manifest.yaml
checksums.json
signature.sig
plugin.wasm 或 worker binary
```

签名输入为固定 canonical Manifest、`checksums.json` 和每个内容文件的摘要。解包前拒绝绝对路径、路径穿越、重复文件名、符号链接、超大文件和未声明文件。签名登记保存 `plugin_id`、版本、`key_id`、Manifest 摘要、包摘要、签名摘要、目标平台和认证结果。

安装收据证明已验证的签名工件。独立质量认证回执由发行评审签发，另外绑定依赖及运行环境锁定文件、权限、风险等级、报告摘要和有效期。两类证据通过同一个精确包摘要关联，详见插件系统及运维交付文档。

## 4. 插件管理器状态和接口

### 4.1 状态维度

安装状态、运行状态、健康状态和路由状态分别保存。

```text
安装：Discovered → Verified → Rejected | Revoked
运行：Prepared → Starting → Active → Draining → Stopped
运行失败：Starting → Failed；Active → Unhealthy → Restarting
健康：Starting → Healthy ↔ Degraded → Unhealthy
路由：Candidate → Routed → Draining → Disabled
```

撤销只禁止新 Turn 路由。已经固定版本的活动 Turn 默认允许完成，除非安全响应策略终止。

### 4.2 Manager API

以下方法属于目标 `PluginManagerService` 的管理面，由启动入口挂载的 `PluginManagerPlugin` 发布。业务调用使用应用编排选定且固定的能力绑定，经对应 Host 派发。管理器停用时停止新的管理和路由选择，活动绑定按既定排空及授权规则收束。

```rust
async fn install_plugin(package: PluginPackage) -> ManagerResult<InstallReport>;
async fn verify_manifest(manifest: PluginManifest) -> ManagerResult<VerifiedPlugin>;
async fn resolve_dependencies(input: LoadRequest) -> ManagerResult<LoadPlan>;
async fn enable_plugin(plugin: PluginId) -> ManagerResult<PluginState>;
async fn disable_plugin(plugin: PluginId, mode: DisableMode) -> ManagerResult<PluginState>;
async fn start_plugin(input: StartPlugin) -> ManagerResult<PluginHandle>;
async fn health_check(plugin: PluginId) -> ManagerResult<HealthReport>;
async fn drain_plugin(plugin: PluginId, deadline: Deadline) -> ManagerResult<DrainReport>;
async fn revoke_plugin(input: PluginRevocation) -> ManagerResult<RevocationReport>;
async fn migrate_plugin_state(input: StateMigration) -> ManagerResult<MigrationReport>;
async fn rollback_plugin(input: PluginRollback) -> ManagerResult<RollbackReport>;
```

所有管理操作都经过主体授权、幂等键、审计和资源版本校验。关键插件停用必须先进入维护状态。

### 4.3 装配流程

启动入口先注册管理插件及可用宿主。管理插件通过声明的 Host Service 取得就绪的实例操作能力，收到健康结果后再发布应用路由。管理插件本身作为可信内建代码随服务端交付。

```text
发现包 → 校验签名和 Manifest → 解析依赖与冲突
→ Policy 审核 → 生成 LoadPlan → 启动候选
→ Worker 握手或 WASI 实例化 → 宿主健康检查 → 确认能力绑定
→ 进入 Candidate → 路由新 Turn → Active
```

任一步骤失败都不能进入 Routed。外部能力由宿主确认后发布为应用层路由，受管调用由服务端校验当前 Cordis Policy 代次。目标由启动入口直接挂载 `PluginManagerPlugin`，其启停由 Runtime 管理，软件版本随服务端发布。Host 回收 Worker / WASI 实例，应用层回滚路由。独立的内建插件装配路径负责 Cordis Service / Event 注册和 Fiber 代际清理。

原生 Worker 与 WASI 共用本机动态包冲突检查。启动按实际选中的签名包建立活动集合，未选中或已停用的包不参与。升级及回滚在预览和持久选版前按完整包摘要核对候选清单。任一侧声明冲突即拒绝。持久选版与路由发布之间，旧活动包和候选都保留冲突约束。已排空或未被选中的旧包不进入新 Turn 的装配集合。

## 5. Worker 和 Wasmtime Host

### 5.1 Worker IPC

首版 Worker 使用 Unix domain socket 或 Windows named pipe，不监听公共 TCP。管理器启动 Worker 时生成一次性 launch nonce，Worker 在 `HandshakeRequest` 中回传 nonce、插件身份、版本、Host API 范围、协议版本和 capability digest。nonce 仅对一次连接有效。

可信本机启动器通过 `--worker "插件ID@版本#ZIP的SHA-256"` 显式选择已安装的原生 Worker。启动前按当前信任根重验 ZIP，核对完整包摘要，并从已签名工件创建独立进程。连接身份和一次性握手均通过后，Worker 完成本地启动检查并调用 `Health`。候选只有在该往返和宿主探测通过后才能切流。服务端在进程断开时撤下路由，停机时等待 Worker 监督任务释放。

Windows 使用独立的 AppContainer 和专属命名管道。创建进程时原子加入限制内存、禁止额外子进程并在句柄关闭时终止成员的 Job。首个线程恢复前核对实际容器令牌，接受连接时核对命名管道的客户端 PID。Worker 环境仅含协议启动参数和 Windows 创建容器必需的系统路径。安装插件只发布文件；没有显式启动设置时保持停用。隔离前置条件失败时，启动报告失败。

本机原生 Worker 支持通过 `--worker-text-tool "uppercase=插件ID@版本#ZIP的SHA-256"` 或 `count_characters` 选择一项只读能力。该选项需要模型配置，对应操作只能由一个运行时提供。签名清单必须精确声明该项工具，无文件、网络、进程或密钥授权。

Worker 在控制连接完成启动握手和健康往返后，使用 `CODEAGENT_WORKER_INVOKE_PIPE` 或 `CODEAGENT_WORKER_INVOKE_SOCKET` 建立调用连接，并在该连接上提供同一份 Worker gRPC 服务。宿主核对连接进程、握手 nonce、协议、能力和健康回执后才发布路由。调用连接承载 `Invoke`、`InvokeStream` 和 `Cancel`。传输不会重连到其他进程，取消标记绑定原调用。一元响应必须匹配请求并明确无副作用。Worker Memory 通过一元调用排序已获授权的候选。

`--worker-provider "插件ID@版本#ZIP的SHA-256"` 显式选择无外部权限的只读文本模型。清单必须恰好声明一个 `capability_type=provider`、`service_version=1` 的能力，能力名取自签名清单。该入口替代回环模型连接，同一配置中须关闭工具和 WASI Memory。Provider 身份按实际插件 ID、软件版本和完整 ZIP 摘要持久固定。

只读模型的 `InvokeRequest.input` 使用 UTF-8 JSON，字段为 `messages`、`remaining_tokens` 和 `remaining_cost_micros`。消息采用单键对象，允许的键为 `System`、`User`、`Assistant` 和 `RetrievedContext`，值为文本。宿主保留检索消息的非特权角色。下例展示完整请求内容：

```json
{"messages":[{"User":"你好"}],"remaining_tokens":64000,"remaining_cost_micros":0}
```

`InvokeResponse.output` 为终态 UTF-8 文本，`usage` 必须存在且 `estimated_cost=0`。宿主将用量记入 Turn 预算和调用账本，并按纯文本处理输出。原始模型上下文最多 64 KiB，每条消息至少占 1 字节。仅模型请求允许 JSON 正文最多 2 MiB，完整 Protobuf 消息最多 2 MiB 加 4 KiB，以容纳 JSON 转义和消息结构。宿主在写入派发事实前按真实编码校验上限。工具请求及所有响应沿用原上限。Worker Provider 的供应商网络能力和模型流式响应需要各自的权限与能力适配。

只读 Worker 候选的 `capability_digest` 使用小写十六进制 SHA-256。输入依次为 UTF-8 字符串 `codeagent.worker.capabilities.v1`、一个 NUL 字节和清单签名使用的规范 JSON。候选登记前，执行器核对宿主握手配置中的 Host API 范围、协议版本和摘要，校验宿主能力白名单与清单声明集合一致且无重复，并验证并发、截止时间和 fuel 配置上限。当前只读适配器要求外部权限声明为空。文件、网络、进程和密钥授权由支持对应隔离能力的宿主施加。

签名 ZIP 候选登记时，将插件版本与完整包摘要绑定。重试需要提供相同包。候选切流后保留 Host 实例身份，断连或开始排空时，监督器只恢复仍就绪且身份与上一条路由相符的实例。上一实例不可恢复时撤下当前路由。新 Turn 访问更新后的路由，在途 Turn 保留原版本并交由应用层处理。

Worker 必须支持 `handshake`、`invoke`、`invoke_stream`、`cancel`、`health`、`migrate_state` 和 `shutdown`。调用包含 request ID、trace ID、主体/工作区上下文、Session/Turn、deadline、取消令牌和幂等键。

只读 Worker 文本工具可由受信任启动器用 `--worker-stream-text-tool <操作=插件ID@版本#sha256>` 显式选择 `InvokeStream`，沿用同一签名包、版本和能力校验。独立调用模式纳入模型装配指纹，原 `--worker-text-tool` 继续使用一元 RPC。

Worker Host 的只读出站流每帧使用原请求 ID，`stream_sequence` 从 1 起逐帧递增。单帧正文最多 16 KiB，整个调用最多 64 KiB 和 1,024 帧。宿主在收到合法终止状态和正常流结束后才交付完整 UTF-8 文本。终止为 `cancelled` 或 `failed` 时丢弃已收到的正文。截断、乱序、错误标识和未协商的续流令牌会终止并撤销该进程的路由。取消保留本次调用的租约，直到核对取消回执或撤销路由。宿主不会把流错误降级为一元重试。

Unix Worker 启动要求当前用户持有规范绝对路径的私有暂存目录。已验签的 `worker` 工件与单次连接的 socket 在该目录下分配，socket 路径通过 `CODEAGENT_WORKER_SOCKET` 传入。Host 核对系统报告的对端用户和启动进程关系，再校验握手中的一次性 nonce。

Linux 依赖受信任的 `/usr/bin/bwrap` 和可用的用户命名空间。进程只能读取暂存工件与系统动态库，通过精确绑定的路径式 socket 通信。用户、进程和网络命名空间、seccomp 和地址空间硬上限限制宿主访问、进程创建和内存使用。进程由 bubblewrap 在父进程退出时收束。

macOS 使用系统 `sandbox-exec` 应用拒绝默认访问的 Seatbelt 配置。配置只授权工件、系统动态库和指定的 Unix socket。独立监护进程持有已启动 Worker 的进程身份，并在宿主连接关闭后终止和回收 Worker。所需隔离工具、内核特性或进程限额无法建立时拒绝启动。

### 5.2 Wasmtime Host

Host 只开放 Manifest 和 Policy 允许的导入函数。每次调用有线性内存、fuel、并发和 wall-clock deadline 上限。Core Wasm 与 WASI Component 共享宿主的封存规则。实际执行耗尽内存、表元素、fuel、来宾输出字节或宿主执行时限时，终止当前执行并记录首个超限资源。健康证据绑定宿主生命周期内的精确签名包，重新创建同包句柄沿用证据。并发限额拒绝、调用取消、输入过大和调用方更早设定的期限只终结当前请求，保留包的健康状态。

本机服务使用可重复的 `--wasm-text-tool <操作=插件ID@版本>` 为模型启用 `uppercase` 和 `count_characters`。每个操作只接受一个路由，同一插件 ID 在目录中只使用一个版本。两个操作可以选择同一个包，也可以选择不同的包。安装库使用当前发行信任根重验完整 ZIP，再核对版本和签名的 `tool` 能力。能力名称与所选操作一致，服务版本为 1。启动器决定启用哪些能力，HTTP 消费端和模型无法指定加载路径、插件 ID 或版本。

首启、持久选版恢复与在线切换复用同一合成探测。文本工具接收合成文本，整份选版的文本探测总限时为 1 秒。记忆组件只接收 4 条合成候选摘要，最多使用 100 毫秒和文本探测剩余时间中的较小值。探测使用实际签名包及其限制，校验真实调用格式和回执。启动时跳过已停用选版。任一活动包探测失败时整批 WASI 路由不发布，释放临时装配位置，保留原持久选版供排查。

目录中的组件共享宿主并发上限。同一已签名包的多个能力还共享该包的并发额度。应用在首次模型派发前持久化包含各操作与完整 ZIP 摘要的 Provider 配置指纹。重复参数的排列顺序不影响指纹。重启后，修改或移除工具路由会拒绝原 Turn 的显式重试，恢复原配置后可重新提交恢复请求。

来宾工件为 Component Model 的 `plugin.wasm`。Manifest 使用 `runtime_kind: wasm` 和 `protocol_version: codeagent.v1.worker`，导出 `codeagent-invoke-v1(input: list<u8>) -> list<u8>`。输入和输出携带现有 Worker Protobuf `InvokeRequest` 与 `InvokeResponse`。文本工具的 `input` 是 UTF-8 文本。成功回执必须匹配服务端生成的请求 ID，包含 `status: completed`、`side_effect_state: None` 及 UTF-8 输出。

当前隔离配置只绑定 `wasi:cli/environment@0.2.0`，返回空参数、空环境与未配置的当前目录。目录、网络、时钟、随机源、进程和密钥均无可调用的宿主接口。清单请求外部权限、必选宿主服务或状态迁移时拒绝启动。每次调用使用独立 Store，继承来宾与宿主各项上限中的较低值，按 Turn 取消与截止时间中止执行。

`--wasm-memory <插件ID@版本>` 或 `--worker-memory <插件ID@版本#包摘要>` 为回环模型启用一个可选排序组件。启用前须通过 Profile 打开 `runtime.memory_retrieval_enabled`。组件包声明 `capability_type: memory`、`name: memory.rank` 和 `service_version: 1`，其插件 ID 独立于同时装配的文本工具。原生 Worker 使用受管白名单选版，要求清单唯一业务能力为 `memory.rank`、权限为空且无状态迁移。WASI 与 Worker 的记忆排序绑定互斥。

SQLite FTS5 先按主体、工作区和会话筛选。组件使用同一 Protobuf 信封，`input` 为 UTF-8 JSON `{"query":"…","snippets":["…"]}`，只包含查询和候选摘要。参考 ID、来源元数据、原始请求标识和主体标识均留在服务端。每次调用生成独立的临时请求标识。Worker 使用经对端认证的 IPC，通过 `Invoke` 接收请求及随机取消令牌，通过 `Cancel` 确认取消。WASI 继续通过宿主作用域取消，沿用原 v1 信封。

Worker 发送查询及候选前，须在独立撤销账本取得共享读调用许可，并持有许可至一元调用退出。多个读调用可并行。撤销与选版使用同一把独占发布锁。在线紧急撤销开始等待时关闭新读调用接纳，等已取得许可的调用退出。读许可无法立即取得时直接使用宿主原排序，响应返回后再次核对撤销证据。

组件返回 `{"indices":[1,0]}` 以选择或重排已有候选。响应正文最多 128 字节，索引从零开始，必须唯一且在候选范围内。空列表表示省略全部候选。Worker 的回执正文先完成业务校验，再计入进程健康窗口。返回格式无效、执行失败或排序超时均采用 SQLite 的原始排序。检索和排序共享 100 毫秒上限，覆盖阻塞任务排队及 Worker 撤销复核。检索超时便跳过引用，排序超时便保留已取得的原始排序。Worker 取消确认由宿主异步等待。最多引用四条，发送给模型的检索上下文最多 4096 字节。排序调用前先核对持久化的模型配置。组件的完整 ZIP 摘要与工具路由共同固定，避免恢复时使用另一个版本计算上下文。

### 5.3 凭据和副作用

Worker 和 WASM 只收到短期 Secret 引用和能力级委托。服务端主密钥、OS Keychain 内容和其他 Session 的引用不能传入插件。副作用调用先提交 Invocation Intent，再执行，结果未知时标记 `OutcomeUnknown`，恢复流程进入 Reconcile 或 Suspended。

启用回环模型和产物工具后，可由可信启动器通过 `--worker-executor <插件ID@版本#包摘要>` 选择签名的 `executor.save_note`。Worker 清单只声明该 Executor 能力，服务版本为 1，宿主文件、网络、进程和密钥权限为空。Executor 传输复用按签名能力校验的 `Invoke` 与 `Cancel`。应用层将调用标识、审批、动作、能力、参数摘要与完整包 SHA-256 一同写入持久账本，再向已认证的 Worker 发送正文的 SHA-256。

Worker 对摘要的确认只允许同一调用继续到宿主的产物发布步骤。宿主按批准权限写入私有产物目录，记录可独立核验的文件摘要。发布前明确失败时关闭为未发布。发布后结果无法确认时保留 `OutcomeUnknown`。重启使用同一包身份及宿主文件证据对账，缺少匹配证据时保留原执行槽。其他副作用驱动需要定义请求数据、最小权限委托、幂等标识和独立对账证据。

## 6. 升级、热替换和恢复

### 6.1 蓝绿升级

```text
预览权限/版本/状态迁移 → 用户确认（高风险或有状态）
→ 校验签名和兼容性 → 启动新版本
→ 握手和健康检查 → Candidate
→ 新 Turn 路由到新版本 → 旧版本 Draining
→ 等待在途调用 → 完成切换或回滚
```

插件健康窗口为 5 分钟。错误率超过 5% 或 P95 超过基线 2 倍时熔断。熔断后固定冷却 60 秒，再执行探测调用。排空超过 60 秒时，活动 Turn 按策略完成、取消或暂停。

本机在线管理支持已安装、可替换的原生 Worker 与无需状态迁移的 WASI 文本工具和记忆排序组件。预览及执行复验签名、完整包摘要、能力与权限。Worker 通过握手和健康探测后才发布。WASI 在隔离配置下编译，并用合成输入验证入口与回执。停用、活动版本和上一版本跨重启保留。

原生有状态 Worker 的迁移需要宿主 SQLite 中已有与源包和 Schema 精确匹配的快照。应用层先暂停旧选版接收新的状态调用，等待进行中的调用完成，再固定源包最新业务状态。60 秒内无法取得独占写入权时返回冲突。候选只转换有界 JSON 对象。宿主校验源和候选状态、暂存结果，再原子发布签名包选版、命令摘要和状态摘要。SQLite 在同一事务转正目标状态与管理回执后，应用层才发布候选路由。状态文本工具与控制 Worker 支持此流程。需要私有状态的 Provider 和 Executor 仍需定义各自的调用与恢复约定。

通过 `--worker-stateful-text-tool <operation=插件ID@版本#包摘要>` 显式启用已签名的 `uppercase` 或 `count_characters`。宿主为每次调用读取当前快照，通过认证 IPC 发送给固定实例，并根据签名 Schema 接纳或拒绝其状态提议。提交核对活动 Turn 和当前状态 revision。提交成功后的相同调用只读取已存回执。工具结果回执随对应 Turn 清理，插件私有状态跨 Turn 保留。在线换版等待正在提交的调用，并在切流后拒绝旧实例发起的新状态写入。

首份控制 Worker 状态在服务停止时使用 `codeagent-server plugin-state-init --data-dir <路径> --worker <插件ID@版本#包摘要> --state <state.json>` 导入。命令持有服务实例锁，复验已安装签名包及状态 Schema。相同初始状态可以重试，已导入不同正文、已导入另一版本或已进入在线管理时拒绝再次初始化。

以 `--worker-stateful <插件ID@版本#包摘要>` 启用状态型控制 Worker。宿主在控制 Worker 和状态文本工具发布就绪前核对持久选版、签名 Schema、管理回执和不可变状态摘要，再通过 `RestoreState` 装载同一包的最新业务状态。迁移候选通过恢复确认和健康探测后才可发布选版证据。回滚仅恢复持久记录的上一签名包及该包最新业务状态，停用保留当前包及其状态并撤下调用路由。选版已发布但管理回执未提交时，运行时冻结调用，重启时核对选版文件与 SQLite 中的确认命令并补齐回执。控制 Worker 的原有 `--worker` 入口继续可用。

状态及签名 Schema 字节数分别限制为 64 KiB，对象成员不得重复。宿主离线校验 Draft 2020-12 的结构子集，支持布尔 Schema、标量类型、对象属性、`required`、`additionalProperties`、同构数组与长度约束。整数接受可精确表示的 64 位有符号或无符号整数字面量。没有实现的断言或引用在预览阶段拒绝迁移。

### 6.2 版本固定

- Turn 接纳时持久保存可恢复的插件装配身份、配置快照和 Secret 引用版本。执行实例的 Fiber generation 由进程内租约固定，重启后核对可恢复身份并取得新租约。
- 一个 Invocation 期间不能切换插件版本。
- 新 Turn 只能选择当前 Routed 版本。
- 版本撤销禁止新 Turn，活动 Turn 默认继续完成。
- 跨版本恢复必须经过 checkpoint 兼容性检查和显式状态迁移。

**当前生产实现。** 在线文本工具、WASI 或 Worker 记忆和 Worker 文本 Provider 在接纳时读取当前发布的装配。目标要求应用编排在 Turn 开始执行前持有已选且固定的能力绑定，兼容现有接纳时持久化的绑定。模型配置、外部工具和排序组件的签名包摘要共同参与计算装配指纹。装配指纹和模型实现版本与 Turn、队列项一起提交。首次派发、重试和审批续跑都按该身份选择实例并获取租约。升级期间仍可匹配排空窗口内的旧实例。实例离开候选后，需要精确原包装配重新可用；当前替代版本、停用状态或不兼容的模型配置都不能接管既有 Turn。已取得租约的在途调用仍按原排空规则完成。

旧数据缺少历史装配身份时保留首次派发补写行为。停用 Worker 文本 Provider 时接纳的 Turn 会记录无模型的装配状态，即使之后启用模型也会以不可用结果结束。停用记忆排序插件后新接纳的 Turn 使用 SQLite FTS5 默认顺序。

### 6.3 失败恢复

```text
读取快照 → 回放领域事实 → 检查 Invocation Ledger
→ 无副作用调用 Retry
→ 可查询副作用调用 Reconcile
→ 无法确认结果标记 OutcomeUnknown
→ Turn 进入 Reconcile 或 Suspended
```

恢复不得盲目重放外部副作用。Worker 或 WASM 重启不能直接改变 Turn 状态，必须由应用层根据账本推进状态机。

无状态受管 Worker 断连后先尝试回退至仍健康且完整身份匹配的上版。没有可用上版时，撤下调用路由并保持已选签名包，按生效健康策略的冷却时间等待，默认 60 秒。同一服务实例内，每个选版管理代次最多自动启动同一精确签名包一次。启动前重新核对选版、完整包摘要、信任和装配冲突，取得新的进程身份并通过握手与健康探测后才恢复路由。同包恢复成功保持原选版修订。启动失败或恢复进程再次断连时撤下该选版。

确认停用或切版会取消旧计划。撤销阻止签名重验通过，管理冻结、维护和服务排空中止恢复。状态型 Worker 和固定绑定沿用撤路及显式恢复路径。进程监督器不读取或写入 Turn 的业务状态，也不重放调用。

受管 Worker 的已撤销选版可以作为显式替换的历史基线。服务复验原始签名 ZIP、安装布局、原收据及固定摘要，再用历史签名 Schema 校验已提交状态。Host API 升级后仍可核对该历史证据。启动、发布新选版和回滚到可运行版本时，目标包须满足当前 Host API 兼容性且未撤销。

## 7. Policy、审批和权限矩阵

### 7.1 Policy 输入

Policy 接收主体、设备、工作区、Session、Turn、插件、能力、资源、动作、参数摘要、预算、风险等级和当前配置快照。

### 7.2 决策结果

```text
Allow
Deny(reason)
RequireApproval(approval_id, expires_at)
```

自动授权入口在向可信启动器返回 `Allow` 或 `Deny` 之前持久提交权限审计。审计重传以请求标识、规范授权绑定和结果去重，每次仍核对当前权限。持久提交无法确认时返回不可重试的 `503`。写锁争用且确认未提交时返回可重试的 `409`。

审批绑定主体、Session、Turn、插件、能力、参数摘要、风险等级、Policy 版本和有效期。参数、插件版本、Policy 版本或权限范围变化时审批失效。

### 7.3 权限矩阵

| 操作 | 普通消费端 | CLI/桌面启动器 | 维护流程 | 审计 |
|---|---:|---:|---:|---:|
| 查看 Session 和事件 | 允许 | 允许 | 允许 | 记录访问 |
| 提交 Turn | 允许 | 允许 | 拒绝 | 记录请求 |
| 工具审批 | 仅绑定主体 | 仅绑定主体 | 允许 | 记录决定 |
| 停用普通插件 | 允许二次确认 | 允许二次确认 | 允许 | 必须 |
| 停用关键插件 | 拒绝 | 拒绝 | 二次确认 | 必须 |
| 插件升级/回滚 | 二次确认 | 二次确认 | 允许 | 必须 |
| 数据删除 | 二次确认+短期令牌 | 二次确认+短期令牌 | 允许 | 必须 |
| 修改信任根 | 拒绝 | 拒绝 | 随服务端升级 | 必须 |

## 8. 安全详细设计

### 8.1 本机认证

服务端只绑定 `127.0.0.1` 和 `::1`。短期令牌使用随机不透明值，服务端只保存哈希、设备、实例 epoch、权限和过期时间。浏览器通过一次性 nonce 换取令牌，nonce 不进入 URL。Web UI 校验 Origin，写请求使用 CSRF 防护。

### 8.2 文件和工作区

路径必须规范化并校验实际文件句柄路径。默认拒绝工作区外符号链接、Windows junction 和 reparse point。执行器使用工作区快照和环境变量白名单。插件不能自行扩大工作区、网络或凭据范围。

### 8.3 审计和脱敏

审计至少包含主体、设备、工作区、Session、Turn、插件、版本、动作、决策、审批和副作用阶段。密钥、完整提示词、完整文件内容和未脱敏工具输出不能进入审计、普通日志、Trace 或诊断包。

## 9. 运维和发布详细设计

### 9.1 默认参数

| 参数 | 默认值 |
|---|---:|
| Turn 总 deadline | 1800 s |
| Provider 调用 deadline | 120 s |
| Tool/Executor deadline | 60 s |
| 健康探测 deadline | 10 s |
| 健康窗口 | 300 s |
| 熔断错误率 | 5% |
| 熔断 P95 倍率 | 2 |
| 熔断冷却 | 60 s |
| 维护排空 | 60 s |
| Session 队列 | 8 |
| SQLite 读连接 | 8 |
| 快照阈值 | 100 个事实或 10 MB |
| Token Bucket | 容量 20，补充 5/s |
| 备份时间 | 用户本地时间 03:00 |
| 备份保留 | 30 天 |

### 9.2 健康和告警

健康分为进程、Cordis、插件、Worker、存储和外部 Provider。告警至少包含状态、原因、版本、Session/Turn 影响范围、最近错误、恢复动作和审计 ID。只对审批、失败、安全和维护事件发送系统通知。

### 9.3 发布门禁

发布必须通过格式、编译、Rust 测试、契约测试、SQLite 迁移和恢复测试、协议兼容测试、依赖扫描、签名校验、故障注入和诊断包校验。高危依赖漏洞、关键迁移失败、协议不兼容、签名失败和关键故障注入失败直接阻断发布。

## 10. 测试矩阵

| 测试组 | 必测场景 | 失败处理 |
|---|---|---|
| Manifest | 未知字段、签名错误、路径穿越、重复文件、版本不兼容 | 安装拒绝 |
| 生命周期 | Fiber 清理、Optional Service、Worker 重启、WASM 超限 | 资源清理和状态收敛 |
| 权限 | 越权路径、网络、凭据、关键插件停用 | Policy 拒绝并审计 |
| 升级 | 蓝绿、排空超时、状态迁移失败、撤销版本 | 回滚或维护 |
| 恢复 | 快照/WAL、事件断裂、未知副作用、旧版本不可用 | Reconcile 或人工处理 |
| 多端 | 并发提交、审批冲突、重连、游标失效 | conflict 或快照重同步 |
| 运维 | 自动启动失败、备份失败、磁盘不足、OTLP 未配置 | 状态文件、告警和维护 |

## 11. 编码前冻结清单

- Manifest JSON/YAML Schema 和签名 canonicalization 测试
- Plugin Manager、Worker Host 和 Capability Gateway Trait
- Worker Protobuf 文件和生成配置
- Policy 权限矩阵和审批 DTO
- SQLite `sqlx migrate` 文件、FTS5 触发器和 GC 任务表
- 蓝绿升级、恢复、删除和维护时序测试
- 默认 YAML Profile 与安全参数覆盖测试
- 发布包、插件 ZIP、Schema Registry 和诊断包校验脚本
