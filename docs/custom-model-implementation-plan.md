# 社区版模型推理链路开发计划

## 审查基线与范围

- 代码基线为 `codex/dev` 的 `c2f031c` 加当前工作区改动。Settings 自动装配与真实网关测试属于该工作区基线。
- 设计基线为 CodeAgentDesign 的 `c21f43b` 加当前本地详设。采用 00、01、02、05 和 09 的社区条款，包含 01 的进程内 v4 契约和 02 的工作区覆盖规则。00/01 在执行前将公开错误改为稳定字符串 `code`、实际收到的上游 `status` 与脱敏 `message`。执行采用的版本指纹（SHA-256 前 12 位）为 00 `E0ED0F29454F`、01 `28633562D5DF`、02 `2783270F5F23`、05 `89631BE6FC56`、09 `4C80A31DACD5`。
- 03 企业目录与内置接入、04 Credit、06 Auto、07 闲时切换、08 企业 guard，以及 09 企业重试、续发与恢复策略留在企业范围。社区仍要验证宿主鉴权、工作区隔离、工具授权、用量预算、图片占位和无企业服务时的行为。

此前真实网关已通过 Settings → HTTPS Chat → 服务端 Turn → 持久化回复 `Hello`，独立 Rust 测试也验证过正文增量、成功终态和用量。现有回归还覆盖路由代次、会话选模、个人默认、Chat 流解析与旧 SDK 投影。这些是迁移基线，覆盖范围以各测试实际入口为准。

## 差距与现有资产

| 事项 | 详设要求 | 当前实现与差距 |
| --- | --- | --- |
| 工作区作用域与代次，01 §3.1.6.6.2、02 §3.1.6.3 和 §3.1.6.5 | 宿主提供认证命名空间和可信 WorkspaceId。目录、Probe、接纳与出站共享有效接入快照。同名项目条目整条覆盖用户条目 | 启动读取进程当前目录，目录请求校验工作区可见性后仍读全局候选。Runtime 用全局 Provider ID 查表，Turn 接纳也按无作用域 ModelRef resolve。已有单 Provider 替换和准备后复核机制，需扩为作用域内的原子发布。这里是生产交付阻断项。见 [启动装配](../crates/core/bootstrap/src/service/serving.rs)、[目录与选模 HTTP](../crates/core/bootstrap/src/model_http.rs)、[接纳](../crates/core/bootstrap/src/turns/admission.rs)、CodeAgentContracts 的 `crates/model-access-contracts/src/services/model/runtime.rs`。 |
| 调用契约，01 §3.1.6.6.1、§3.1.6.6.3、§3.1.6.6 第 4、5 节 | 可信作用域、调用目的、控制项、能力与预算。冻结路由、协议、codec、代次和重试策略。出站前领取一次发送许可 | 已有 `ModelRef`、`PreparedCall` 和单次分发保护。推理经 `prepare_call` 准备，再调用 `PreparedCall::stream(AdapterCall)` 或 `PreparedCall::complete(AdapterCall)`。目录模式的正式 Turn 由 AgentLoop 直接调用 `prepare_call` 和 `stream`。完整 v4 注册面及控制项和发送许可仍按本计划推进。见[模型调用接入指南](model-inference-usage.md)。 |
| 协议与传输，01 §3.1.6.6 第 4 节、02 双协议 | 核心 Transport 只处理 HTTP、字节、帧和定时器。装配层登记独立 Chat/Responses codec。接入包装器补基础地址和认证 | 当前 HTTPS Adapter 直接构造 Chat 请求与 SSE 解码，已有 SSE 分帧、边界检查、截止、取消和 Hyper 禁用取消请求自动重试。缺 Responses、通用 codec 和共享发送面。显式 NonStream 需要上游 JSON 模式。Settings HTTPS 当前传空工具列表，现有工具流用例主要覆盖解析和回环端口。见 [HTTPS](../crates/core/plugins/model-management/model-providers/src/https.rs)、[传输](../crates/core/plugins/model-management/model-providers/src/transport.rs)、[流测试](../crates/core/plugins/model-management/model-providers/tests/streaming.rs)。 |
| 错误与终态，00 §3.1.6.3 第 2 节、01 §3.1.6.6 第 4 节 | codec 归一内部失败。流式与聚合失败通过同一投影交付稳定字符串 code、实际收到的上游 status 和脱敏 message。未收到上游响应时省略 status。原始响应与厂商码仅供授权诊断 | 开发前 ModelFailure 主要承载 category 和已核验用量，普通流截断缺专门分类，Chat `length` 走资源错误。补 200 内失败、Truncated、MaxTokens 成功终态和 413 两类语义。同步区分未准备、重复分发等调用契约错误。见 CodeAgentContracts 的 `crates/core-contracts/src/model.rs`、[现有传输状态映射](../crates/core/plugins/model-management/model-providers/src/transport.rs)。 |
| 输入与计量，01 §3.1.6.6.7–8 | 能力以 codec 基线、接入和模型约束收窄。社区图片剥离占位。按尝试核验互斥的普通输入、缓存读写及输出，宿主和 SDK 共用结果 | 已有 Token 用量、部分缓存用量、宿主预算和 checkpoint 恢复限制。现有 Chat 用量把缓存输入表示为总输入的子集，需在将推理终态映射到内核时防止重复扣量。模型域还缺能力协商、图片投影和完整 CostTracker。现有 Chat 编码 256 KiB 上限与详设文本 7 MB 不同，需核对宿主和传输限制后统一。见 [Chat 编解码](../crates/core/plugins/model-management/model-providers/src/protocol.rs)、[宿主预算](../crates/core/plugins/execution-and-scheduling/agent-runtime/src/v1/agent_loop/execution.rs)。 |
| 自定义接入，02 | 来源可见、凭据加密优先和环境回退、旧格式可调用但只读且不进候选。停用保留候选，选中本地拒绝 | 当前仅装配完整、启用、明文凭据的 HTTPS Chat 接入。旧格式仅解析，停用和未支持协议被跳过，配置错误的完整接入可能中止整次启动。Volcano 显式入口已有 24h SQLite 发现缓存、旧缓存导入、单飞和故障降级，Settings 静态接入没有复用。见 [Settings](../crates/core/plugins/model-management/model-custom/src/settings.rs)、[发现](../crates/core/plugins/model-management/model-custom/src/discovery.rs)。 |
| 选择与接纳，05 | 单次覆盖、逻辑与物理目标及来源、保存选择的版本复核、显式恢复默认、角色和别名、真实切换的事务事件 | 已有固定选模、个人默认、新会话初始化、旧 Turn 稳定绑定和重启恢复。原 Turn 接纳能在路由解析前回放幂等回执，目前请求与持久绑定缺可选 model 覆盖和版本化选择证据。现有会话选择只支持 fixed，没有详设的 default 语义和事务内 ModelSwitched。见 [选择插件](../crates/core/plugins/model-management/model-selection/src/plugin.rs)、[接纳事务](../crates/core/plugins/context-management/session-management/src/storage/admission/contract.rs)、[宿主回归](../crates/core/bootstrap/tests/model_catalog.rs)。 |
| 社区重试，09 | 默认 SingleShot，显式带界策略。内部尝试使用同一绑定，重放查看可见输出、工具副作用及父预算 | 当前没有 PreparedCall 内模型尝试重试。宿主 checkpoint 文本恢复预算已有独立实现，继续复用其绝对时限与保守扣量语义。旧 SDK 投影用例已有，当前投影可能在内部 BlockStart 发布 message_start，重试前需对齐首个可交付内容批次。现有 Token 信号也需补逻辑请求与物理尝试标识。见 [旧 SDK 投影](../crates/core/plugins/model-management/cac-llm/src/legacy_stream_projection.rs)、[Token 信号](../crates/core/bootstrap/src/events/transient.rs)、[宿主恢复预算](../crates/core/plugins/execution-and-scheduling/agent-runtime/src/v1/agent_loop/execution/retry_budget.rs)。 |
| 管理与 SDK 入口，01/02/05 | `GET /api/v1/models` 与 `/api/v1/model-providers` 管理及 Probe，保持既有 v2 目录兼容 | 活动目录入口是 `GET /api/v2/config/providers`。已有回环凭据运维探测属于另一入口。需要接通按作用域读取和管理的宿主路由，以实际注册和请求通过为验收依据。见 [路由注册](../crates/core/bootstrap/src/lib.rs)、[凭据运维](../crates/core/bootstrap/src/service/model_credentials.rs)。 |

## 开发顺序与验收

### P0.1 绑定作用域，保住生命周期

- 复用 SettingsProvider、WorkspaceBinding 和分层读口，显式解析项目与用户来源。用认证命名空间、可信 WorkspaceId 和接入 ID 建立有效路由键。贯通目录、默认解析、接纳、调度和出站复核；先交付可测试的只读快照与批量发布接口。
- 保留已持久化的模型绑定和旧唯一身份回退。建立新旧绑定版本、端点/协议/凭据轮换的兼容与撤销策略。保留正在运行流与尚未出站调用各自的生命周期语义。绑定标识与日志不承载原始密钥。
- 验收两个授权工作区使用同名接入与同模型 ID、不同地址或凭据。测试伪造/越权工作区、项目覆盖不完整、项目与用户同名、重复加载、并发替换、已排队及重启恢复。任一请求都不得跨作用域回落。未装载企业组件时基础推理与会话鉴权仍生效。

### P0.2 迁移 Chat，打通 v4 分发

- 扩展模型域内部 CallConfig、AdapterCall、CallPurpose、ModelCapabilities、ProtocolFeatures、AttemptFailure、CallFailure 和 v4 版本。冻结 codec、接入和请求控制，保留系统提示逐次构建。加入独立 codec 注册与发送许可。AgentLoop 将正式 Turn 的输入转换为 `AdapterCall`，通过同一运行时准备并读取模型流。
- 将 Chat 编解码迁到协议库，由装配层登记。核心共用 Transport、连接池、请求约束、SSE 分帧与传输定时器。分别覆盖连接、首个有效内容、流空闲、绝对截止，心跳或用量不能结束首内容计时。保留一份终态和一份用量结算。
- 验收录制样本覆盖 SSE 和真正的 NonStream JSON。确认缺 codec、能力冲突、过期、重复分发与首次轮询前撤销的出站数。确认可选控制项逐项报告降级。在 `prepare_call` 后分别验证 `stream` 和 `complete`，并用正式 Turn 回归验证 AgentLoop 消费流。普通限流及 HTTP 200 内嵌限流均归一为 `rate_limited`，保留各自收到的上游状态。区分 `context_window_exceeded` 与 `request_payload_too_large`、输出上限与异常断流、主动取消与网络失败。未收到上游状态时省略该字段。
- 保留已通过的 Settings Chat 真网关 Turn 与旧 SDK 流回归。构造 Chat 工具定义、授权函数调用、工具回传与最终正文的实际 HTTP 样本。分别验收协议的多工具块支持和内核单动作约束。执行器接收成功终态中的工具动作。

### P0.3 接入 Responses 与社区输入输出基线

- 每条接入固定一份协议和传输包装器。对同一 API 前缀分别验证 `chat/completions` 与 `responses`。Responses 覆盖 instructions、工具定义及结果、按 output/item/content 索引组装、`call_id` 回传、终态快照去重、模型输出上限、SSE/JSON 等价与失效终态。跨轮状态由宿主管理。同 codec 透传允许回传的推理项。
- 同步完成每条配置的模型能力与降级校验、文本入口的输出和上下文约束、互斥用量和推理终态到内核动作的映射。真实 HTTPS 双协议 Turn 分别验收，Responses 使用独立可用接入。图片进入对外入口前，先验收社区投影占位。完整图片处理和细粒度费用归属在后续阶段扩展。

### P1 社区生命周期、选择与重试

1. 凭据、候选、发现：接通原有安全存储适配、加密优先和按接入环境回退。保留旧格式只读调用与停用诊断。复用 SQLite 缓存、旧格式导入、24h TTL、单飞、冷失败和旧快照退避。声明模型保持槽位顺序并在接入内去重，跨接入保留同名模型。候选与出站读同一作用域快照。确认允许 HTTP(S) 的详设和目前 HTTPS-only 部署约束如何一致处理。确认删除主模型位后仍有其它模型位或远端目录时的候选期望。
2. Probe：同一作用域、同一 Server Runtime、codec 和传输。验收无会话、有权限、单飞、取消、脱敏、模型约束下的小预算以及启用重试时仍只有一次物理发送。真实网关测试夹具与正式 Probe 分开验收。
3. 选择：先补 HTTP、会话 WS 与 SDK 的单次 model 覆盖，再补逻辑/实际目标、来源和版本化快照。相同幂等键与同一显式模型回放原收据，换显式模型冲突，原路由下线不破坏已入库回放。显式恢复默认区分新会话初始化语义。仅真正切换时同事务写 ModelSwitched，显式手选写切换历史。补社区角色与别名，不写旁路会话。
4. 重试：先完成每次尝试的可见性、工具状态和用量，再打开重发。默认 1 次，启用且未设上限默认最多 3 次物理请求。Probe 与明确单发的旁路用途始终 1 次。使用同一绑定与模式，等待服从 Retry-After、取消和绝对截止，重发前重新领取许可。未知重放证据禁止重发。记录 model_request_id 与每次真实发送的 attempt_id。验收首个内容前、旧 SDK 出口已接纳后、可确认撤回的消费者、工具已开始、退避期间撤销和宿主重启。公开终态与用量都只结算一次，保留可核验的尝试统计。

### P2 管理与兼容交付

- 增加 `/api/v1/model-providers` 中的读写、启停、密钥、模型位和模型行管理。串行重读来源和预建快照，再原子写用户文件、原子提交完整路由快照、清除受影响缓存。写盘失败保留旧路由。写盘成功而发布失败时保留旧完整快照，报告应用失败并重读已持久化配置重试。
- 项目覆盖或旧格式的管理拒绝分别验证稳定业务码、来源、只读原因及文件/路由/候选零变更。验证密钥占位、并发写和读写 scope。扩展 `GET /api/v1/models` 并保留 v2 读契约。若发布切换能力，要求兼容流的宿主实际入口通过 SDK 验收。
- 保留 `--model-config` Volcano 入口，等 Settings 实现覆盖其有效用例并通过回归后再审查迁移与清理。只在当前分册和仓库边界内增加契约；Cordis 属于独立工程，若遇框架缺口按仓库规则归因和跟踪。

## 验证与清理口径

每个里程碑均先跑无外网的确定性测试，再用隔离目录完成目标协议的服务端 Turn 冒烟。失败用例同时断言物理发送次数、公开终态次数和用量归属。保留现有 L0、旧 SDK、发现缓存和恢复绑定的回归覆盖。真实网关样例用独立启用的测试，避免在常规套件使用用户凭据。

本轮已运行以下离线锁定回归，合计 77 项通过，零失败。真实网关用例按默认设置跳过，本轮没有重发实际模型请求。

- `core-services --test model_runtime`，10 项。
- `cac-llm`、`model-custom`、`model-providers`、`model-selection`、`model-access`，65 项。
- `core-bootstrap --test model_catalog`，2 项，覆盖排队与重启前后的选模绑定及个人默认。

## 执行记录

已实现可信工作区路由与整条覆盖、配置原子换代、发现目录保留、Chat 与 Responses 的共享 HTTPS 传输、同链路 Probe、社区有限重试、单次 Turn 覆盖、会话选模与恢复默认，以及 Provider 管理 REST 接口。模型失败通过脱敏的 `model_error` 写入现有 `TurnFailed` 事件。实际联通性和复验命令见[社区模型手工验证指南](community-model-manual-verification.md)。

完整 v4 可扩展注册契约、完整 StopReason 与多模态投影、通用控制项降级、非 Windows AES 兼容和 Provider 管理 SDK 绑定仍待补齐。当前社区 Settings 只启用 HTTPS，自定义工具验收覆盖现有内核可执行的固定工具类型。
