# CodeAgent 插件系统

## 进程内插件与动态插件

目标中 `KernelPlugin`、应用编排、可信能力、`PluginManagerPlugin` 及 Worker / WASI Host 都直接运行在 `cordis-kernel` 上。应用层通过 Service 组装本轮能力。最小 Kernel 可用模型接口独立执行纯文本 Turn，工具、记忆和模型后端可通过契约替换或增强。管理插件由启动入口挂载并随服务端发布，第三方代码通过 Worker / WASI 宿主接入。[系统逻辑视图](codeagent-architecture.md#35-系统逻辑视图)

## 插件开发指南

### 内建插件接口

服务端运行模块直接实现 `cordis-kernel` 的插件接口，声明必需和可选 Service，并将资源归属到自己的运行代次。应用编排从就绪 Service 选择实现，将能力绑定注入 `KernelPlugin`。Provider 可单选替换，工具和检索能力可按顺序组合。授权门禁和生产存储仍满足可信策略及恢复契约。

### 动态插件包契约

- Plugin ID、版本和 Host API 兼容范围
- 配置 Schema 和默认值
- 能力、必需和可选宿主 Service 声明
- 依赖的 Service 和权限声明
- Worker 或 WASI 协议约定的初始化、调用、取消和健康检查
- 错误分类、健康检查和资源清理
- 私有状态 Schema 和迁移策略

### 资源管理

后台任务、Event listener、定时器、文件句柄和子进程必须归属于明确 Fiber generation。插件不能把资源放入全局静态状态，也不能依赖 FiberHandle 丢弃触发清理。

### 调用约束

插件调用必须接受 deadline、取消信号、trace_id 和调用 ID。副作用调用需要幂等键和结果未知处理。插件不能绕过 Policy、Approval 或 Executor。

### 替换声明

插件应声明是否允许替换、兼容的 Service 版本、状态迁移能力和蓝绿切换能力。不可替换插件不能通过 YAML Profile 临时开放替换。


## 插件清单与装配设计

### Manifest 内容

当前签名包使用严格的 v1 `manifest.yaml`。下列字段与 Rust `PluginManifest` 对应。只有 `required_services`、`optional_services`、`conflicts` 和 `permissions` 可省略，省略时为空依赖、空冲突声明或空权限。未知字段会被拒绝。完整示例见 [Manifest 字段详设](detailed-design-plugin-security-operations.md#31-manifest-字段)。

```text
manifest_version
plugin_id
plugin_version
publisher_id
key_id
runtime_kind
target_platforms
host_api_range
protocol_version
capabilities
required_services
optional_services
conflicts
permissions
config_schema
state_schema
replace_policy
state_migration
health_policy
resources
artifact_sha256
```

### 装配流程

```text
发现 → 签名校验 → 版本校验 → 依赖解析 → 权限审核
→ 生成 LoadPlan → 启动候选实例 → 健康检查
→ 宿主确认能力可用 → 发布应用层路由
```

图中的 LoadPlan 由动态插件管理器生成，用于解析签名包依赖和候选路由。可信内建插件由服务端 Rust 启动代码显式挂载。Cordis 的声明式 Loader 是独立的进程内装配机制。任一步骤失败时，Worker 与 WASI Host 回收各自的实例，应用层撤销候选路由。内建插件停用时由 Cordis 清理 Fiber 和代次资源。

### 替换策略

内置插件通过代码配置声明可替换能力集合。运行时配置只能选择集合中的实现。动态插件替换必须经过 Service 契约、权限、协议和状态兼容检查。

### 失败策略

关键插件启动失败时阻止依赖它的能力启用。非关键插件可以按 Profile 禁用并报告健康状态。插件不能自行绕过管理器注册或直接修改路由表。


## 插件签名设计

### 签名方案

首版使用 Ed25519。服务端安装包内置受信任公钥，插件管理器使用该公钥验证 ZIP 包签名。公钥随服务端版本发布，公钥轮换通过服务端升级完成。

服务端升级时切换内置插件公钥。候选 ZIP 的发行签名绑定包内插件信任根。前后两版使用不同的发行公钥时，旧发行根另外签署换根授权，绑定旧版本、新版本、两份 ZIP 摘要和新公钥指纹。同根使用该根签署的沿革授权候选。门禁流程见[相邻版本发布门禁](operations-and-delivery.md#相邻版本发布门禁)。

签名输入采用固定的 Manifest canonical form、`checksums.json` 和插件内容摘要，Manifest 记录 `key_id`、签名算法、目标运行形态和平台架构。ZIP 解包前拒绝绝对路径、路径穿越、重复文件名、符号链接和超出大小上限的条目。Worker 二进制必须匹配已认证的平台和架构，WASM 模块必须匹配 Manifest 中声明的 WASI 能力和资源上限。

### ZIP 包内容

```text
manifest.yaml
plugin.wasm 或 worker binary
checksums.json
signature.sig
```

### 校验流程

```text
读取 ZIP → 限制路径和大小 → 校验 checksums
→ 验证签名 → 校验 Plugin ID 与版本
→ 校验 Host API、协议、权限和状态 Schema
→ 写入插件登记 → 允许启动
```

签名校验失败、Manifest 与内容不匹配或插件版本不满足 Host API 范围时，插件不能进入装配计划。

### 发布和撤销

签名密钥由发布系统管理。插件登记保存签名摘要、发布者、发布时间、版本和撤销状态。被撤销的版本禁止新 Turn 使用，已经开始的 Turn 允许完成，除非触发独立的安全终止策略。

普通撤销通过可信本机启动器离线执行。操作者先正常排空并停止服务，再提交已安装插件版本、完整签名包 SHA-256 和撤销原因。命令与运行中的服务共用实例锁，运行中拒绝请求。确认签名和摘要后发布永久撤销证明。使用相同版本、摘要和原因重试返回原证明。已提交的副作用按原账本核对，重启后不得调用被撤销包或用其他版本替换已固定的版本。停用只改变本机选版，轮换信任根随服务端发布，两者与永久撤销记录各自生效。

Worker 工具、Provider、执行器和记忆排序以及 WASI 文本与记忆在派发时按插件 ID、版本和完整包摘要复核独立撤销账本。已固定的路由也要复核，命中撤销证明时阻止后续调用。当前服务在证据发布后立即锁存精确撤销，防止标记在运行中丢失或被回退后重新装配、回滚或继续调用。锁存只维持拒绝，撤销重放与冷启动仍核对磁盘证据和主库投影。账本不可读、损坏或摘要冲突时关闭该调用。记忆排序不可用时使用可信检索返回的原顺序。

对已确认的插件事故，可信启动器或持有托管专用凭据的原生客户端可在线提交精确包紧急撤销。服务验签后先在独立账本持久记录紧急撤销，阻止新派发，收束精确匹配的 Worker 进程和 WASI 调用，再投影主库安全审计。HTTP 客户端断开后，已接纳的撤销继续持有实例租约。停机可中断尚未发布证据的撤销，已发布的撤销在最终快照前继续收束。主库不可写时仍执行持久撤销及收束，主库恢复后从独立收据补投。原命令可重试，已登记的普通撤销和紧急撤销不会互相改写。发现信任根或 Provider 凭据失陷时，仍需对应的处置流程。


## 插件目录设计

### 目录内容

插件目录记录插件 ID、版本、签名摘要、来源、Host API 范围、协议版本、运行形态、权限、替换策略、状态 Schema 和健康状态。

### 来源

首版只支持安装包内置插件和本地签名 ZIP 插件包。未签名、来源未知或兼容范围不满足的插件进入 Rejected 状态。插件管理器不从任意本地路径或远端目录直接装载代码。

### 查询

用户和状态面板可以查询已安装、已启用、已停用、健康异常和已撤销插件。目录读写由插件管理器负责，普通插件不能修改自己的目录记录。


## 插件依赖图设计

### 依赖类型

- Required Service
- Optional Service
- Conflicting Plugin
- Replacement Group
- Runtime Host Dependency

### 解析规则

管理器根据 Manifest 生成依赖图，检查缺失依赖、循环依赖、冲突版本和 Realm 配置。Required 依赖缺失时插件不能进入 Active。Optional 依赖缺失时插件可以启动并标记 `Degraded`，必须报告缺失能力、受影响功能和恢复条件。

当前原生 Worker 的业务 IPC 尚未绑定 Cordis 宿主服务。已成功装配但缺少可选依赖时，本机日志分别记录提供方缺失和版本不匹配计数，并给出 Worker 角色及重新装配条件。Manifest v1 没有依赖到具体功能的映射，状态范围保留在该角色的可选功能。日志中的诊断字段不会进入 OTLP，现有 v1 HTTP 字段沿用原定义。

已验签的无状态原生 Worker 工具、Provider 和记忆排序在业务派发时核对服务端当前 Policy 代次。固定 Worker 与在线切版复用这一门禁，退役代的旧路由停止接纳。核对使用原签名包和能力绑定，宿主副作用仍按既有审批来授权。

当前 WASI 宿主未向来宾开放 Cordis Service 绑定。声明必需宿主服务的包无法装配。仅声明可选宿主服务的包可以装配。`POST /api/v1/status/health-check` 在 `plugins[].status` 返回 `degraded`，在 `plugins[].dependencies` 返回缺失数量及 `bound_services: 0`。来宾导出同名能力也不会建立宿主绑定。停用、封存和运行故障优先按实际状态报告。运行状态接口的 `wasi_health.state` 仍记录组件探测状态，因此 `ready` 可与依赖降级同时出现。

固定、在线和历史 WASI 文本工具及记忆排序都在装配时绑定当前 Cordis Policy 代次。业务调用与合成健康探测进入来宾前复核该绑定，Policy 退役后旧绑定停止接纳。因 Policy 不可用而暂缓的调用不计为来宾故障。记忆候选仍在宿主侧完成会话范围筛选。

WASI 整批启动成功和在线换版成功后，每个存在可选依赖缺口的签名包记录一条本机诊断。诊断包含缺失数量、组件角色和重新装配条件，日志保留在本机。失败候选和只读状态查询不生成装配日志。

### 变更影响

Service Provider 变化触发依赖目标重算。只改变同一个实现的 hot-update 字段时保留 Fiber。改变依赖位置、协议或权限时需要 Fiber replacement 或插件版本切换。

插件状态分为四个维度。安装状态包括 `Discovered`、`Verified`、`Rejected` 和 `Revoked`。运行状态包括 `Prepared`、`Starting`、`Active`、`Draining`、`Stopped` 和 `Failed`。健康状态包括 `Starting`、`Healthy`、`Degraded`、`Unhealthy` 和 `Restarting`。路由状态包括 `Candidate`、`Routed`、`Draining` 和 `Disabled`。状态面板必须展示这些维度，不能把签名撤销、进程停止和健康降级混成一个状态。

`Revoked` 只禁止新 Turn 路由到该版本。已经固定该版本的活动 Turn 允许完成，除非安全响应策略明确终止，运行和路由状态分别记录排空与终止过程。


## 插件风险分级

### 风险因素

- 是否访问文件、网络、进程或密钥
- 是否产生不可逆副作用
- 是否拥有持久化写权限
- 是否能影响 Policy、路由或其他插件
- 是否需要独立状态迁移

### 分级

| 等级 | 示例 | 默认运行方式 | 升级确认 |
|---|---|---|---|
| Low | 只读解析、格式化、观测 | 内建或 WASM | 自动 |
| Medium | Provider、检索、普通工具 | 内建、WASM 或 Worker | 配置策略决定 |
| High | 命令执行、文件写入、密钥和外部副作用 | Worker 或受控内建 | 必须确认 |
| Critical | Policy、SessionStore/TaskStateStore/EventStore、核心 Kernel、签名校验 | 可信内建 | 必须进入维护流程 |

风险等级参与权限、隔离、升级、停用和审计策略。风险等级只能提升不能降低，部署配置和插件声明都不能把 High 或 Critical 降为更低等级。


## 插件认证设计

### 认证层级

| 层级 | 条件 | 可用范围 |
|---|---|---|
| Built-in Trusted | 源码评审、依赖审计、契约和故障测试 | 进程内 Cordis |
| Signed External | 签名、Manifest、协议、权限和兼容性校验 | WASM 或 Worker |
| Local Experimental | 本地签名和显式 Profile 启用 | 测试环境或受限能力 |
| Rejected | 未签名、版本不兼容或安全检查失败 | 不允许装载 |

### 认证结果

每个插件版本单独认证。认证结果记录插件版本、依赖锁定摘要、签名摘要、Host API、协议、风险等级、测试报告和有效期。依赖、WASM Runtime、Worker 基础镜像或权限变化时重新认证。认证不代表插件拥有额外权限，权限仍由 Policy 决定。

外部插件的发行认证使用独立的 Ed25519 评审公钥。已验签 ZIP 的插件 ID、精确版本、包 SHA-256、Manifest SHA-256 及签名 SHA-256 来自实际工件。评审环境固定 Host API、协议、目标平台和运行方式，记录依赖锁定文件、运行环境锁定文件及签名权限声明的 SHA-256。发行评审可提高风险等级。涉及文件写入、外部网络、密钥、创建进程或 Executor 的声明至少归入 High。原生 Worker 与 WASI 在各自实际目标系统完成评审。

可信 CI 报告绑定同一工件及锁定环境，记录 Manifest、签名和协议、权限隔离、依赖评审、运行时调用及故障恢复的通过结果。发行评审验证这些证据后对回执签名。核验先验证评审签名和原报告摘要，再比较当前工件、环境、权限、风险和有效期。工件或上下文变化、有效期结束均需复认证，校验工具返回具体原因。报告篡改、错误评审公钥及签名不合法直接拒绝。现有签名 ZIP 的安装与运行仍执行宿主兼容性、签名和 Policy 校验。认证回执用于发布门禁及复认证，旧包可以继续沿用既有运行语义。


## 插件健康与熔断设计

### 健康状态

```text
Starting → Healthy
Healthy → Degraded
Degraded → Healthy
Degraded → Unhealthy
Unhealthy → Restarting → Healthy
Healthy → Draining → Stopped
Verified → Revoked
```

健康报告包含协议版本、能力集合、依赖状态、并发数、错误率、延迟、资源使用和最近故障。

### 熔断规则

应用层按插件和版本维护错误窗口。默认使用 5 分钟窗口，错误率超过 5% 或 P95 延迟超过基线 2 倍时进入熔断。熔断期间停止新调用，保留状态和指标，经过固定 60 秒冷却期后执行探测调用。冷却期属于非安全运行参数，可以由 YAML Profile 调整，但不能缩短到零。

生产 WASI 装配按精确签名包分配健康窗口。同一文本包的多项工具能力共享业务样本及熔断状态，记忆排序按独立配置的包计分。陷阱和无效业务响应计入错误，宿主取消、调用方期限和并发配额拒绝沿用原窗口。冷却后的合成探测不读取实际 Session。宿主忙时归还探测名额，下一轮可继续探测。健康恢复后才重新开放业务，撤销与资源耗尽封存优先。Runtime API 使用 `unavailable` 表示常规熔断状态。

在线回切复用目标包已有的熔断状态。目标仍在冷却或管理请求无法在探测预算内完成恢复时，确认返回 503，当前选版和修订保持。冷却到期后可在新的确认请求中恢复探测，即使该包已停用或热历史实例已释放。达到原有成功次数后，持久选版锁内会在原子替换前再次检查候选原有 Policy 代次、撤销和封存状态及断路器。未通过复核时保留当前选版及历史回执。

健康窗口由宿主按插件运行实例维护。已有可信延迟基线时直接使用。缺少基线时，同一健康周期内的窗口积累 20 次成功调用后，取其近秩 P95 固定为该实例基线，最低为 1 毫秒。基线成熟前按错误率判断。P95 判断使用基线成熟后接纳的调用，错误率保留当前健康周期窗口内的业务样本。宿主上报的 P95 使用有界直方图估算，熔断按实际超限样本数判断。

冷却结束后最多同时进行一个探测。主动 Health RPC 的回执只推进熔断状态。连续三次探测成功恢复业务调用，任一次失败重新开始冷却。旧健康周期结束的在途调用仍进入监控报告，它的结果不改变当前熔断状态。

受权操作者通过 `GET /api/v1/plugins/{plugin_id}/runtime`、Web 插件管理窗口或 `codeagent-client plugin status` 查看原生 Worker 的宿主观测。连接状态、持久选版和断路器分开显示。调用窗口提供当前窗口时长、调用样本数、错误率、估算 P95 及延迟基线。读取不发起探测，返回值不含调用内容、凭据或来宾诊断。固定 Worker 支持只读状态查询，无可执行的在线变更。没有业务统计的控制 Worker 只显示连接状态。

原生 Worker 连接监听已持久发布的 YAML Profile。窗口长度、错误率、P95 倍率和冷却时间可原地更新，活动探测保留原租约和截止期，冷却继续从现有故障时间计起。窗口回滚可重用该实例已保留的样本。窗口增长不会恢复此前已经过期并移除的历史。调用权、并发预算、已选插件版本及启动时延迟基线均由原始装配约束。

首版使用固定冷却时间。探测成功后恢复少量流量，连续健康后恢复正常路由。探测失败则重新进入冷却状态。

### 降级

Provider 只能切换到代码配置允许的备用实现。状态存储和 Policy 等核心插件没有可替代实现时，相关能力进入维护状态。YAML Profile 不能临时增加备用 Provider，也不能让管理器自动选择未声明的 Provider。


## 健康与可靠性历史方案对比

当前默认方案已经确认。本文保留其他方案，用于后续架构演进时比较。

### 熔断恢复方式

背景是插件连续失败时需要防止错误扩散，同时决定何时恢复流量。

| 方案 | 说明 | 优势 | 代价 |
|---|---|---|---|
| A | 固定冷却时间后探测，推荐 | 规则简单，容易运维 | 不会根据故障类型自适应 |
| B | 指数退避探测 | 对持续故障更友好 | 状态和参数更复杂 |
| C | 人工确认后恢复 | 安全边界最强 | 自动恢复能力低 |

### Provider 降级

背景是模型 Provider 不可用时是否切换其他实现。

| 方案 | 说明 | 优势 | 代价 |
|---|---|---|---|
| A | 只允许代码配置的备用 Provider | 行为可审计，推荐 | 需要提前编译和配置备用实现 |
| B | 按 YAML Profile 动态选择 | 灵活 | 配置错误可能改变模型行为 |
| C | 自动选择任意可用 Provider | 可用性高 | 成本、隐私和行为不可控 |

### 密钥轮换

背景是 Provider 密钥或设备凭据需要更换时，如何处理活动 Turn。

| 方案 | 说明 | 优势 | 代价 |
|---|---|---|---|
| A | 旧密钥允许当前 Turn 完成，新 Turn 使用新密钥，推荐 | 行为连续，切换安全 | 旧密钥短时间仍然有效 |
| B | 立即撤销旧密钥并终止活动 Turn | 安全响应快 | 会中断执行 |
| C | 新旧密钥并行到人工确认 | 可控 | 运维成本高 |


## 插件升级交互设计

### 升级预览

升级前展示插件 ID、旧版本、新版本、签名状态、Host API、权限变化、状态迁移、预计资源和受影响 Turn。高风险插件和包含状态迁移的插件必须用户确认，低风险无状态插件可以按发布策略自动升级。

### 执行阶段

```text
预览 → 用户确认 → 校验 → 启动候选 → 健康检查
→ 蓝绿切换 → 排空旧版本 → 完成或回滚
```

### 失败显示

失败结果包含阶段、插件版本、错误分类、旧路由状态、候选版本状态和可执行恢复动作。失败不会自动删除旧版本。


## 插件停用设计

### 停用规则

停用插件前停止新调用，等待或取消在途调用，撤销路由，执行 Fiber 和 Worker 清理，写入停用事实。依赖该插件的能力进入 Pending 或 Disabled 状态。

### 关键插件

SessionStore、TaskStateStore、EventStore、Policy 和核心 Kernel 不能通过普通状态面板停用。必须进入维护流程，完成依赖检查、活动 Turn 处理和二次确认后才能停用。

**当前生产实现。** 可写服务通过自研 `cordis-kernel` 装配 SQLite、Policy、Kernel、应用编排、配置、恢复、接入、动态管理和宿主插件。Policy 发布应用层共享的 Capability Gateway，审批和托管副作用使用该实例。Kernel 依赖 SQLite 和 Policy，常规、在线换版及原生 Worker 调度均通过其工厂取得 Turn 执行器。服务退出时先排空调度，再按依赖逆序关闭 Fiber。

只读恢复保留 SQLite、校验后的事件读取和对外诊断接入。启动复核转入只读恢复时，服务卸载运行能力和授权插件，之后开放诊断。如果此时还存在待重新装配记录，服务保留该记录并拒绝本次启动。状态接口的 `observations.cordis` 返回 Fiber 计数，手动健康检查返回 Cordis 聚合结果。

SQLite 持久化插件以一个 Cordis Fiber 提供 Session、Turn 和 Event 存储。它采用离线停用。可信操作者进入稳定人工维护并停止服务，离线命令取得同一 `service.lock` 后，从现有主库只读核对维护修订、确认回执和完成审计。二次确认把停用状态、维护证明和选择修订写入独立账本。停用期间启动会在监听、挂载插件及打开数据库前结束。启用过离线控制的数据目录保留独立初始化见证，控制账本缺失或损坏时保持关闭。

Policy 和 Kernel 复用这条离线控制路径及同一个账本。同一实例在同一时刻只允许一个关键插件停用或待重新装配。首次确认非 SQLite 目标时，账本同时完成格式升级与停用提交。确认、回执和重新装配见证都绑定本次选择的目标。重新装配在发布见证前验证指定 Fiber 与业务持有的真实 Cordis Service 绑定。

重新装配由离线二次确认发起。下一次启动须在原主库及其维护证明一致时，实际挂载 SQLite Fiber，并检查主库结构、会话事件尾部及备份可恢复性。证据和服务装配通过后才将待重新装配记为启用。装配成功后的服务继续处于人工维护，待操作者显式退出后恢复业务调用。

重装配验证可因停机而中止。写入完成记录并同步账本后，服务才发布与该修订匹配的完成见证。如果账本中的完成记录已可读取，但见证尚未发布，下一实例继续按待重新装配处理，复核同一份维护证明和运行健康后再补齐提交。进程内导出的设备凭据和附件服务句柄在持有主库访问权期间共享实例锁，离线控制须等待这些句柄释放。

### 恢复

重新启用插件时重新执行 Manifest、依赖、权限、Schema 和健康检查。已有 Turn 是否恢复由应用层根据状态机和调用账本决定。


## 动态插件协议

### 协议选型

动态插件协议采用 Protobuf/gRPC。Rust 消息代码使用 `prost` 生成，RPC 服务使用 `tonic` 实现。消息包使用 `codeagent.v1.common`、`codeagent.v1.plugin`、`codeagent.v1.worker` 和 `codeagent.v1.client`。Protobuf 定义稳定消息和版本字段，gRPC 提供双向流、deadline、取消和结构化状态。WASM 插件通过 Wasmtime Host Adapter 使用同一组逻辑契约，Worker 通过 gRPC 暴露协议。首版动态插件只允许 Provider、Tool、Memory 和 Executor 能力，Policy、SessionStore、TaskStateStore、EventStore、签名校验和核心 Kernel 必须使用可信内建 Rust 插件。

### 连接阶段

```text
connect → handshake → protocol negotiation → capability report
→ permission grant → health check → ready
```

握手必须包含 plugin_id、plugin_version、host_api_range、runtime_kind、protocol_version 和 capability_digest。

首版 Worker 不监听公共 TCP 端口。Worker Host 与执行器为实例建立用户专属 Unix domain socket 或 Windows named pipe，并在启动时传递一次性连接 nonce。宿主校验 Worker 的握手 nonce 和能力摘要，管理插件在宿主确认实例及能力就绪后发布应用路由。连接关闭或 Worker 重启后 nonce 立即失效。

Wasmtime Host 只开放 Manifest 和 Policy 允许的导入函数，并为每次调用设置线性内存、fuel、并发和 wall-clock deadline 上限。Core Wasm 和 WASI Component 在实际耗尽执行资源时封存同一宿主中的确切签名包。并发配额拒绝、调用取消、输入过大和调用方期限保留包的原健康状态。Runtime GET、Web 和 CLI 可读取当前 WASI 装载状态及宿主记录的首个超限资源。

### 调用消息

调用请求包含 request_id、trace_id、session_id、turn_id、capability、input、deadline、cancellation_token 和 idempotency_key。响应包含 request_id、status、output、error、usage、duration 和 side_effect_state。

### 流式调用

流式调用使用 `stream_sequence`、chunk、terminal_status 和 resume_token。连接中断后，是否支持续流由能力声明决定。不能续流的调用由应用层根据调用账本判断是否重试或对账。持久领域事件仍使用 Session 内的 `sequence`。

### 升级协议

新 Worker 先完成握手和健康检查，再进入蓝绿路由。旧 Worker 进入 draining 后停止新请求，等待固定版本的在途调用结束。超过排空期限时由应用层决定取消、暂停或保留旧 Worker。

### 健康与故障

Worker 必须报告启动状态、依赖状态、并发数、资源使用、最近错误和协议版本。管理器负责超时、重启、熔断和回滚。


## 兼容性与版本设计

### 版本维度

CodeAgent 同时管理以下版本。

| 版本 | 作用 |
|---|---|
| Host API | Plugin 与服务端的宿主契约 |
| Plugin | 插件实现自身版本 |
| Service | 类型化能力契约 |
| Event | 事件结构和语义 |
| Worker Protocol | Protobuf/gRPC 协议 |
| Data Schema | SQLite 数据结构和持久事实 |
| Client API | `/api/v1` 等消费端接口 |

### 兼容规则

- 增加可选字段属于兼容变更。
- 改变字段语义、删除字段或改变状态迁移规则需要主版本变更。
- Plugin 只能声明支持的 Host API 范围。
- Service 替换实现必须保持契约和错误语义兼容。
- 活动 Turn 固定插件软件版本和配置快照。
- 数据 Schema 迁移必须可检测、可记录，失败时保留旧版本恢复路径。

### 版本协商

Worker 在握手阶段协商协议版本和能力集合。客户端通过 API 版本访问服务端，服务端通过能力发现返回可用字段和事件类型。未知事件类型必须允许客户端跳过或进入兼容处理。

### 废弃流程

废弃接口先标记 deprecated，默认保留两个小版本周期，再删除。删除前更新插件 Manifest、客户端 SDK、迁移脚本和文档索引。

插件签名撤销后，管理器禁止新 Turn 路由到被撤销版本。已固定该版本的活动 Turn 允许完成，恢复流程根据调用账本决定是否继续使用、暂停或转入人工处理。
