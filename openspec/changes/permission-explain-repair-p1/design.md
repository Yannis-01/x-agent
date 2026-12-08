## Context

需求见 `proposal.md`。本次只交付定位与修复设计，不把诊断原型当作正式修复。

### 已确认的失败链

以实际运行包的提交 `d21f7b1e` 隔离检出；复制本机模型设置到临时配置目录，在顶层开启解释；公开会话与 prompt API 产生真实 Bash 审批，全程不放行工具。

1. 原包的解释接口返回 HTTP 200、`success=false`，未生成解释。
2. 仅加入阶段诊断后，确认 `settings_read enabled=true`、`request_lookup_ok`。随后两个服务查询分别返回 `Undeclared { name: "codeagent.model.inference" }`、`Undeclared { name: "codeagent.model.provider" }`，尚未进入模型准备。
3. 只为诊断临时追加模型依赖声明后，进入 `runtime_found`、`runtime_prepared`，但约 8,024 ms 后失败。
4. 在相同原型上只把用途改为 `CallPurpose::Auxiliary`，同一本机模型在约 20,021 ms 后返回 HTTP 200、`success=true`、非空解释正文、risk LOW 和风险说明，`parse_ok=true`。源码确认原来的 `AutoClassifier` 用途被运行时收紧到 8 秒，故依赖声明与调用用途是两个独立的实际故障点。

脱敏定位证据位于忽略目录 `tmp/permission-explain-live/`：`result-undeclared.json`、`result-dependency-prototype.json`、`result-auxiliary-prototype.json`，以及仅供复现的 `diagnostic-prototype.patch`。正式方案仍需执行下列 RED/GREEN 与生命周期验证；诊断原型只证明根因，不代表正式方案已经实施。

直接原因是插件调用方违反已使用版本的服务依赖约定，不是模型未配置、审批 ID 不存在或 Cordis 缺陷：

- `permission-approval/src/plugin/permission_approval.rs::PermissionApprovalPlugin::inject` 为避免模型变化重建审批状态，刻意没有声明两个模型服务。
- 同文件的 `apply` 却把该插件的 `Context` 交给 `ModelServiceTextCompletion`。
- `permission/src/permission_evaluate/complete_model_text.rs::CompleteModelText::complete_text` 把未声明依赖与真正缺少服务都映射为不可用；解释器再次把错误映射成 `None`；HTTP 层最终丢失失败阶段。
- 锁定的 Cordis `ed84beb1` 的 `GenerationAccess::publication` 对未声明且非自身发布的服务返回 `ServiceLookupError::Undeclared`。宿主根上下文能访问，不代表插件上下文有同样权限。

现有测试缺口：`bootstrap/tests/permission_explain_server.rs` 的开关误放在 `permissions` 对象中，且只查询不存在的请求；`permission_model_features.rs` 使用根上下文和固定 completion，不能发现真实插件上下文的依赖错误。

### 横切约定

策略: 自主设计
参考源: 无；当前生产实现用于定位缺陷，行为依据是本 change 的规格。

- 不改、复制 Cordis 实现，不绕过 `InjectSpec`，不把宿主根上下文交给业务插件。
- 同一审批 L2 仍只有一个 crate；解释适配入口位于该 crate 的 `src/plugin/`。
- 业务 Service 访问使用 `get` 返回的 `ServiceRef` 和 `call/call_async`；解释组件不拥有审批存储。
- 复用现有 Tokio 运行时；不引入运行时迁移或新三方依赖。
- 测试代码全部放到 crate 同级 `tests/`；生产 Rust 遵循已安装的 rust-coding-contract 的分配、错误传播和非 panic 约束。
- 模型输入和输出不写日志或操作记录；业务失败通过结构化内部结果映射固定字符串，不输出原始错误。
- 本任务不修改用户已有配置或其他未完成变更；诊断原型、调用证据、构建输出仅放在忽略目录或隔离检出中。

### 知识路由

tags: [async]
routed_skills: [rust-async]

已消费运行包的 `rb-knowledge-routing`、`rust-async` 及 async-concurrency/async-constraints 参考。其 DeepRust 运行时专属建议不适用于本仓既有 Tokio 装配；本任务遵守项目的单运行时边界。PB-A unavailable：本机无已构建 PB-A 图谱及可用查询工具；PB-C unavailable：项目无源仓图谱；结论以锁定依赖源码和实际 Server 请求为准。

## Goals / Non-Goals

**Goals:** 修复真实插件上下文不能访问模型、解释误用分类超时、失败原因丢失三个问题；通过现有 Server HTTP 接口验证解释内容正常返回。

**Non-Goals:** 按用户确认，本 change 不公开接口、不生成或修改 SDK、不接入 TUI；不新增工具描述与历史对话收集；不更改审批授权、模型默认选择、auto 分类器风险决策或审批存储的总体生命周期；不默认替用户开启全局功能。

## Decisions

### 文件结构

下面是 Server 修复的实施写集。所有文件归任务组 1，按模型接线、错误返回和 480 秒时间策略实施。

| 文件 | 职责 | 依据 | 归属任务 |
|---|---|---|---|
| `crates/core/plugins/agent-permissions-and-security/permission-approval/src/plugin/permission_explanation.rs`（新增） | 独立解释组件、声明依赖、发布解释服务 | `specs/permission-explanation-delivery/spec.md:15-25` | 1 |
| `crates/core/plugins/agent-permissions-and-security/permission-approval/src/plugin/permission_approval.rs` | 撤去状态组件里的模型解释装配 | 同上 `:15-25` | 1 |
| `crates/core/plugins/agent-permissions-and-security/permission-approval/src/plugin.rs` | 登记解释组件模块 | 同上 `:15-25` | 1 |
| `crates/core/plugins/agent-permissions-and-security/permission-approval/src/lib.rs` | 重新导出解释组件 | 同上 `:15-25` | 1 |
| `crates/core/bootstrap/src/service/runtime_plugins.rs` | 挂载解释组件并绑定 HTTP 服务 | 同上 `:7-25` | 1 |
| `crates/core/plugins/agent-permissions-and-security/permission/src/permission_evaluate/complete_model_text.rs` | 调用用途、截止时间、类型化失败 | 同上 `:27-65` | 1 |
| `crates/core/plugins/agent-permissions-and-security/permission/Cargo.toml` | 仅为开发测试启用 Tokio test-util，验证 480 秒边界 | 同上 `:55-65` | 1 |
| `crates/core/plugins/agent-permissions-and-security/permission/src/permission_modes/model_auto_classifier.rs` | 将类型化文本失败映射到现有分类失败 | 同上 `:55-65` | 1 |
| `crates/core/plugins/agent-permissions-and-security/permission-approval/src/contracts/permission_approval/explain_permission.rs` | 解释结果及固定失败分类 | 同上 `:27-53` | 1 |
| `crates/core/plugins/agent-permissions-and-security/permission-approval/src/contracts/services/permission_approval/explain.rs` | 更新类型化服务转发签名 | 同上 `:27-53` | 1 |
| `crates/core/plugins/agent-permissions-and-security/permission-approval/src/permission_approval/explain_permission.rs` | 分阶段生成解释并分类失败 | 同上 `:7-65` | 1 |
| `crates/core/bootstrap/src/permission_http.rs` | 映射解释结果，不吞没错误阶段 | 同上 `:27-53` | 1 |
| `crates/core/plugins/agent-permissions-and-security/permission-approval/tests/plugin/permission_approval.rs` | 真实插件依赖与状态隔离回归 | 同上 `:15-25` | 1 |
| `crates/core/plugins/agent-permissions-and-security/permission-approval/tests/permission_model_features.rs` | 错误分类、解析与原有分类器兼容回归 | 同上 `:27-53` | 1 |
| `crates/core/plugins/agent-permissions-and-security/permission/tests/permission_model_completion.rs`（新增） | 真实 runtime 与 Provider 的用途及截止时间 | 同上 `:55-65` | 1 |
| `crates/core/bootstrap/tests/permission_explain_server.rs` | 完整 Server 成功、关闭与鉴权验证 | 同上 `:7-13`、`:71-81` | 1 |
| `crates/core/bootstrap/tests/unit/permission_http/tests.rs` | 响应映射的字面量矩阵 | 同上 `:27-53` | 1 |
| `docs/permission-framework.md` | 配置、失败结果、装配及 Server 调用说明 | 同上 `:7-81` | 1 |

验收直接调用现有 HTTP 接口；写集不涉及 OpenAPI、SDK 生成文件或外部 TUI 仓库。

### D1-1. 用独立解释组件声明模型依赖

在审批 L2 内新增 `PermissionExplanationPlugin`，名称 `codeagent.permission-explanation`。`inject` 声明：

- 必需：`PermissionApprovalService`、`SettingsProvider`。
- 可选：`LlmRuntimeService`、`ModelProviderService`。

`apply` 从当前组件上下文创建 `SettingsPermissionReader`、`ModelServiceTextCompletion` 和 `ModelPermissionExplainer`，发布现有 `ExplainPermissionService`。即使模型尚未出现，也发布可返回 `model_unavailable` 的解释服务。模型服务随后出现或代次变化时，由 Cordis 重建解释组件；重新查询当前依赖，不保留退役服务的原始 Arc。

`PermissionApprovalPlugin::apply` 只负责审批状态、工具询问与授权效果，不再发布解释服务。`bootstrap::mount_permissions` 在审批服务就绪后，通过现有 `BuiltinRuntime::mount_service` 挂载解释组件，并使用现有 `ServerState::bind_permission_explainer` 绑定 HTTP。该组件仍属同一 crate/L2；不新增插件目录条目或外部框架包。HTTP 继续按每次请求解析当前服务代次。

不选择仅在状态组件追加模型依赖作为正式修复：对照原型证明这样能越过 `Undeclared`，但它把额外的模型代次变化直接耦合到持有 Pending 状态的组件，与原代码刻意保持审批状态独立的目标冲突。也不选择传入宿主根 `Context`，因为那会掩盖依赖与权限边界。

本设计只承诺解释组件自身重建不关闭审批。已有 SettingsProvider、权限服务依赖导致审批组件整体重建的行为不在这里改写；全 L2 卸载仍按既有规则取消 Pending，不承诺跨整个审批插件重启保留请求。

### D1-2. 显式区分辅助解释与 auto 分类调用

`ModelServiceTextCompletion` 增加 `with_purpose(CallPurpose)`，缺省继续为 `AutoClassifier`，以保持现有 auto 调用不变；解释组件显式设置 `Auxiliary`。使用现有枚举值，不修改外部契约仓。

解释调用默认 deadline 为 480 秒（8 分钟），由用户在本轮明确指定。解释组件显式调用 `with_timeout(Duration::from_secs(480))`；共享适配器的缺省超时不整体上调，避免改变 auto 分类调用。把 runtime 路径与 Provider 回退路径放进同一个受 `tokio::time::timeout` 控制的完成过程；Provider 路径目前缺少这一外层等待上限，也一并补齐。超时映射为 `Timeout`，退出等待并丢弃该调用 future；runtime 的专用 cancellation token 在超时时取消。Provider 使用既有 CallContext 的 deadline，不声称能强制终止不合作的外部实现。

优先 runtime，只有 runtime 服务确实不存在时尝试 Provider；runtime 已存在但准备/调用失败时不自动换 Provider，避免重复请求与绕过模型选择策略。每次解释是辅助的单次模型调用，不授权工具、不带工具定义，不修改会话模型选择。

### D1-3. 保留阶段化失败，而不泄露底层内容

在共享文本模块引入 `ModelTextFuture` 与 `ModelTextError`，替代把所有文本失败塞进任意字符串的做法。错误为 `Unavailable { stage }`、`Failed`、`Timeout`、`EmptyResponse`；阶段枚举至少区分 Lookup、Bind、Prepare。原 auto 分类器显式把这些错误映射为其现有失败处理，不改变风险决策。

解释业务契约引入 `PermissionExplainOutcome::Generated(PermissionExplanation)` / `Unavailable(PermissionExplainFailure)`，替代 `Option<PermissionExplanation>`。内部仍通过 `PermissionFuture` 传播意外调用失败；HTTP 将这类未分类内部失败固定映射为 `permission.explain.internal_error`，不使用 `unwrap_or(None)`。

| 触发分支 | 固定 error 字符串 | 模型出站 |
|---|---|---|
| 成功读到开关 false 或缺省 | `permission.explain.disabled` | 0 |
| 读取配置失败 | `permission.explain.settings_unavailable` | 0 |
| 请求查询明确 NotFound | `permission.explain.request_not_found` | 0 |
| 请求查询其他存储/服务失败 | `permission.explain.approval_unavailable` | 0 |
| 模型槽缺少、绑定或准备失败 | `permission.explain.model_unavailable` | 准备阶段不得出站生成 |
| 已准备调用失败 | `permission.explain.model_failed` | 至多本次调用 |
| 解释 deadline 到期 | `permission.explain.timeout` | 不自动重试 |
| 无文本、JSON 无法解析、空白 text、非法 risk | `permission.explain.invalid_response` | 已调用 |
| 未预期内部业务错误 | `permission.explain.internal_error` | 不隐含执行权限 |

读取顺序维持为：读取配置 → 验证开关 → 查询请求 → 构造说明 → 准备及调用模型 → 解析。开关关闭时不查询模型；未知请求不调用模型。请求查找失败分类来自类型，不匹配错误字符串。

继续要求模型回复为 JSON 对象，risk 忽略大小写后仅接受 LOW/MEDIUM/HIGH；正文必须存在且去空白后非空。已有 `reasoning` 缺失可继续映射空 riskDesc，以免不必要收紧兼容性；不从任意自然语言中猜测 JSON、不把失败回复当正文。既有工具名/入参取值和 4,000 字符输入上限本次保留。

成功与业务失败继续 HTTP 200；解释 Service 缺失或 Cordis 服务调用在入口不可用时继续 503；缺凭据继续 401；v1 同名路径继续 404。保留当前 JSON 字段，不新增外部 DTO、不把固定 error 字符串冒充新的 wire 字段。

### D1-4. 保持现有 Server 接口边界

直接调用现有 `GET /api/v2/permission/{requestID}/explain` 验收，保留认证、路径、GET 方法、无请求体、接口可见性和响应形状。服务端授权继续复用现有权限接口边界，不引入客户端自行指定模型凭据。验收工具的等待预算须覆盖 Server 的 480 秒执行上限和响应返回时间；这只是测试工具设置，不涉及产品 SDK 或 TUI 改动。

### D1-5. 用真实插件上下文与公开 API 锁定成功链路

重写现有完整服务解释测试：顶层开关正确写入；本地可控模型对首个 prompt 返回 Bash tool call，公开 API 创建会话并发起 prompt，通过权限列表获得真实请求 ID，再调用解释接口。上游对解释请求返回事先固定的 JSON，例如正文 `仅输出联调标记，不修改文件`、risk LOW、reasoning `检查工具权限解释链路`。

断言实际收到带工具名及参数的模型请求、HTTP 成功正文等于固定值、解释后审批仍 Pending、测试命令产生的目标输出/执行计数未发生。测试最后通过公开拒绝/会话停止路径结束等待并清理服务。禁止用 FakeExplainer 代替这条测试；FakeExplainer 只用于 HTTP 响应形状单元测试。

插件级测试从其真实 `PluginRunContext` 访问模型；分别覆盖只有 runtime、只有 Provider、二者都没有及后挂载模型。不能只从 Runtime 根上下文构造解释器，因为根上下文恰好会掩盖本次缺陷。

## Risks / Trade-offs

- [新增组件装配漏接] → Bootstrap 与插件真实上下文两层回归；完整 Server 测试必须取得 `success=true`。
- [模型服务变化使旧引用退役] → HTTP 沿用当前代次解析；解释组件不持有审批状态，模型依赖变化测试观测同一审批 ID 与执行计数。
- [共享文本接口影响 auto 分类器] → 默认用途保持 AutoClassifier，显式错误转换，重跑分类器真实模型测试；不把诊断原型里全局改 Auxiliary 的代码交付。
- [模型自然语言格式不稳定] → 先保留严格 JSON 约定，返回 invalid_response；不靠宽松抽取掩盖协议问题。
- [仅有真实云模型测试不稳定] → 可控上游为 CI 判据；真实本机模型仅补充发布前验收证据，不要求云模型返回逐字固定文案。
- [消费方依赖 error 英文原句] → success、字段与状态保持兼容，文档说明 error 改为固定原因键，并确认消费方没有匹配原句。

## Migration Plan

1. 先让真实插件上下文、8 秒截断与完整 Server 成功用例在当前实现下失败，记录 RED。
2. 实施组件拆分、用途与错误分类，再把上述测试运行到 GREEN。
3. 通过现有 Server HTTP 接口验证解释成功、错误返回和 480 秒边界。
4. 构建新 Core 运行包，用本机既有模型和独立配置重跑本次探针；只保留脱敏的调用阶段与解释响应证据。
5. 本次不修改当前用户配置。回滚时回退整个 change，不保留诊断输出或半套组件装配。

## Test Design

### 测试策略

- 单元测试通过已存在的 `#[cfg(test)] #[path]` 入口组织在 `tests/unit/`；不在 src 内定义测试体。
- 插件集成测试通过真实插件 Context 与公开 Service；HTTP 集成测试通过公开会话、prompt、权限、解释接口构造与观测状态。
- 可控上游记录内存请求，不记录敏感模型资料到日志；调用预期、错误字符串、LOW/MEDIUM/HIGH 与不执行工具的断言在写测试前固定。
- 9 秒延迟场景保留真实可控上游覆盖；在 permission crate 的 Tokio 开发依赖启用 `test-util`，用暂停时钟分别推进到 61、479 和 480 秒，验证超过旧 60 秒仍可成功以及 480 秒才超时，避免测试实际等待 8 分钟。两种模型入口都验证相同边界；另保留注入短 timeout 的等待上限回归。

### Spec → Test 映射

下表中 `spec` 指 `specs/permission-explanation-delivery/spec.md`；同一参数化测试必须实际遍历列出的全部输入。

| 行为 | 前置 | Test Function | Type | 期望值 |
|---|---|---|---|---|
| 正常解释 | 已认证、顶层 true、真实 Bash Pending、上游分别给 LOW/MEDIUM/HIGH | `sdv_server_explains_pending_tool` | sdv | 200、success=true、正文为指定字面量、对应 risk、无 error；Pending/执行 0 `[spec:11-13]` |
| 后挂载模型 | 真实解释组件先启动、同一个 Pending、随后发布 runtime 或 Provider | `sdv_explainer_late_model_keeps_pending_request` | sdv | 发布前 model_unavailable，发布后 success=true；同 ID `[spec:19-21]` |
| 解释组件重建 | Pending 后撤回/重发模型，真实组件依赖重建 | `sdv_explainer_restart_does_not_resolve_approval` | sdv | 审批 ID/Pending 不变，批准/拒绝/取消事件 0，执行 0 `[spec:23-25]` |
| 缺省及关闭开关 | 顶层缺失、false；另含仅嵌套 permissions 的 true | `sdv_explainer_disabled_never_calls_model` | sdv | 三种均 disabled、模型出站 0 `[spec:31-33]` |
| 配置读取失败 | 有服务、设置读取器返回错误 | `sdv_explainer_distinguishes_failure_stages` | sdv | settings_unavailable `[spec:35-37]` |
| 请求不存在 | 顶层 true、请求 ID missing | `sdv_explainer_distinguishes_failure_stages` | sdv | request_not_found、出站 0 `[spec:39-41]` |
| 模型准备失败 | 两槽都无、默认模型无效、bind/prepare 分别失败 | `sdv_explainer_distinguishes_failure_stages` | sdv | 每项 model_unavailable `[spec:43-45]` |
| 模型调用失败 | 已准备、模型 Finish Err，错误夹带测试令牌/路径/响应 | `sdv_explainer_distinguishes_failure_stages` | sdv | model_failed，固定响应不含敏感夹具 `[spec:47-49]` |
| 回复非法 | 空串、空白正文、非 JSON、缺 explanation 字段、risk=EXTREME、risk 空串、risk 缺失 | `sdv_explainer_rejects_invalid_model_reply` | sdv | 各项 invalid_response `[spec:51-53]` |
| 解析风险边界 | LOW/MEDIUM/HIGH、对应小写；非法值同上一行 | `sdv_explanation_parsing` | sdv | 合法值对应枚举，非法值无解释 `[spec:11-13,51-53]` |
| 超过分类器及旧解释上限 | runtime 上游在第 9、61、479 秒分别返回 JSON，解释 Auxiliary/480 秒 | `sdv_explanation_uses_auxiliary_deadline` | sdv | 各组 success=true；auto 保留 AutoClassifier 策略 `[spec:59-61]` |
| 两入口都受限 | runtime/Provider 各自悬挂，暂停时钟推进到 479/480 秒；另测注入短 timeout | `sdv_completion_timeout_covers_both_backends` | sdv | 479 秒仍等待，480 秒两入口均 Timeout；无审批放行 `[spec:63-65]` |
| 鉴权与版本 | 缺 Bearer 的 v2、带 Bearer 的 v1 | `sdv_server_explain_auth_and_version` | sdv | 分别 401/404、模型出站 0 `[spec:71-73]` |
| 完整成功装配 | 公开 create/prompt/list/explain、真实组件、本地上游 tool call | `sdv_server_explains_pending_tool` | sdv | 实际解释出站 ≥1、固定正文、Pending 不变 `[spec:79-81]` |
| HTTP 形状及未知内部错误 | 注入每个 Outcome 与意外 Err | `explain_response_follows_sdk_shape` | ut（内部） | success/字段/各固定 error 按 D1-3 的字面量矩阵；Err 不变 None `[spec:27-29]` |
| 原 auto 模式 | 原有写操作、真实模型输出 allow/deny/ask | `auto_mode_decides_by_the_mounted_model_service` | sdv | 原有判定、拒绝计数与失效处理不变 `[permission/tests/permission_auto_model.rs:158-180]` |
| Review Focus：假模型假成功 | 完整服务测试中移除依赖声明或不发解释模型请求 | `sdv_server_explains_pending_tool` | sdv | success 或上游请求断言失败，不能变成零用例通过 `[spec:79-81]` |
| Review Focus：关闭与嵌套误配置 | 缺省/false/嵌套 true，具有真实 Pending | `sdv_explainer_disabled_never_calls_model` | sdv | 不调用模型，不以模型不可用掩盖关闭 `[spec:31-33]` |
| Review Focus：模型短暂撤回 | 解释组件模型依赖在 Pending 时变化 | `sdv_explainer_restart_does_not_resolve_approval` | sdv | 解释可失败或重建，工具不执行、审批不被本组件取消 `[spec:23-25]` |
| Review Focus：敏感失败原文 | Finish Err 内含测试 key、工具参数、绝对路径 | `sdv_explainer_distinguishes_failure_stages` | sdv | 固定原因字符串，日志/响应无夹具原文 `[spec:47-49]` |
| Review Focus：Provider 挂起 | 无 runtime、Provider future 不完成 | `sdv_completion_timeout_covers_both_backends` | sdv | 注入 deadline 后返回 Timeout `[spec:63-65]` |

## Review Focus

1. 完整服务只做 unknown-request 或替换最终解释结果时容易假绿：`1.1/1.2` 的完整服务测试必须有真实审批与模型出站断言。
2. 只把开关写进 `permissions` 的旧夹具会悄悄关闭功能：`1.3/1.4` 覆盖缺省、false 和嵌套 true。
3. 直接给状态插件追加可选模型依赖可能取消 Pending：`1.1/1.2` 验证解释组件自身重建不动审批；全审批 L2 重启仍按既有规则。
4. 模型错误携带提示词/令牌/路径时不能进入错误展示：`1.3/1.4` 用含敏感标记的夹具验证固定映射。
5. 只修 runtime 分支仍可能让 Provider 回退永久等待：`1.5/1.6` 对两入口分别强制超时。
