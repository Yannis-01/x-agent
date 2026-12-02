## Context

本变更记录 P1 的实施和合并 master 后的接口复核。Core 的 `configuration_and_feature_flags` 插件在 YAML Profile 和配置发布之外增加特性开关。独立 FlagHubSDK 仓实现规则求值、缓存和 HTTP，根 `Cargo.toml` 固定完整 Git 提交。Cordis 插件负责服务发布、代次接纳、覆写与 Profile 衔接。Core 与两种客户端共用无 Cordis 依赖的 `crates/common/feature-flag-runtime`。

文中的 `code/` 指 CodeAgentDesign 仓（提交 4a73445）的路径；`插件篇` 指 `code/function_spec/内核/Core-Infra/详细设计-内核-基础设施-04-特性开关.md`，`系统规格` 指 `code/system_spec/内核/基础设施/系统设计-内核-基础设施-特性开关.md`，`SDK 篇` 指 `code/function_spec/内核/Core-Infra/详细设计-内核-基础设施-附-特性开关SDK.md`。

### 横切约定

策略: 翻译→重构
参考源: 插件篇:629-903（扩展点、FeatureRegistry、配置响应字段）；系统规格:203-290（功能特性 5–14）、319-335（流程逻辑）、356-367（US-06–US-10）；插件篇:440-453（刷新与登录重建流程）；插件篇:995-1035（配置项与属性来源）

- 评估整体 fail-open：一切失败路径返回调用方默认值或注册默认值，不向功能代码抛错（插件篇:644-649，系统规格:377）。
- 覆写优先级 Session > Process > Remote，覆写只在内存，不持久化（插件篇:692-752，插件篇:29）。
- FlagHub 请求先查版本再拉配置，接口超时上限 5000 毫秒；空特性表拒绝写入内存与磁盘；401 与拉取失败只告警一次（系统规格:217-225）。
- 单次配置响应体上限 16 MiB（`MAX_RESPONSE_BYTES`，可经 `FeatureFlagApiClientOptions::max_response_bytes` 调整）：按 `Content-Length` 预检并在读取后复核，超限按不可用处理，不反序列化。
- 定时刷新默认关闭，显式开启时间隔 5 分钟加一次性 ±10% 抖动（系统规格:226-233）。
- 三条初始化路径非阻塞幂等，就绪信号先于初始化完成（系统规格:243-251）。
- 密钥解析链：显式入参 > `FF_SDK_KEY` > 构建期常量；地址由 `FF_API_BASE_URL` 覆盖 `ENTERPRISE_API_BASE_URL`，只影响开关后台（系统规格:252-258）。
- `CODEAGENT3_INTERNAL_FC_OVERRIDES` 由集成层统一解析后注入 Process 级覆写，首次使用时懒解析并进程内缓存，JSON 非法视为无覆写（插件篇:1032）。
- sdkKey 不写入日志；凭据 header 标记为 sensitive（插件篇:930）。
- 源码注释与测试命名沿用 Core 仓既有约定（中文注释、描述性测试名），不采用 RustBot 编码契约的 `ut_`/`sdv_` 前缀与全英文注释要求；AGENTS.md 的测试目录布局优先。

### 知识路由

tags: [async]
routed_skills: [rust-async]

命中依据是 `async fn`、`.await` 与 `JoinHandle`。`rust-async` 的叶子只记录 ylong_runtime 与 Tokio 的差异；本变更全部运行在 Tokio 上，无迁移项，唯一运行时约束由 Core 工作区保证。

## Goals / Non-Goals

**Goals:**

- 把插件篇的三个扩展点与 FeatureRegistry 发布为 Cordis 类型化服务，并让刷新任务随代次退出。
- 让 Core、TUI、无界面客户端三个进程各自持有运行实例，共用磁盘缓存。
- 把 Profile 的 `feature_flags` 映射接入远程覆写并跨重启保留。

**Non-Goals:**

- 业务插件对开关的消费接线（agent_coordination、task_management、context_assembly 等仍是预留 L2）。
- 企业登录提供方本身（`auth_provider_impl`）；本变更只提供身份发布入口。
- FlagHubSDK 内部实现，由独立仓与其自身设计负责。

## Decisions

### 文件结构

| 文件 | 职责 | 依据 | 归属任务 |
|---|---|---|---|
| `crates/core/contracts/core-contracts/src/feature_flags.rs` | 评估结果、来源、覆写级别、属性集合等共享数据类型 | 插件篇:662-671、插件篇:692-702 | 1 |
| `crates/core/contracts/core-services/src/base/feature_flags.rs` | 四个 Service 槽与对应 backend trait | 插件篇:629-752、插件篇:753-840、插件篇:867-903 | 1 |
| `crates/core/contracts/core-contracts/src/identity.rs`、`crates/core/contracts/core-services/src/base/identity.rs` | 账号身份与只读订阅 | 系统规格:259-266、系统规格:375 | 1 |
| `crates/common/local-credentials/src/enterprise.rs`、`crates/core/plugins/infrastructure/identity-and-credentials/src/plugin/account.rs` | 从启动器环境与全局用户缓存读取初始企业身份并发布变更 | 系统规格:268-281、插件篇:1013-1014 | 1 |
| `crates/common/feature-flag-runtime/src/lib.rs`、`state.rs` | 进程内求值链、覆写表、属性表与注册默认值 | 插件篇:233-260、插件篇:692-752 | 1 |
| `crates/common/feature-flag-runtime/src/process.rs` | 环境变量解析链、运行时属性采集、FlagHub 绑定 | 系统规格:252-258、系统规格:268-281、插件篇:995-1035 | 1 |
| `crates/common/feature-flag-runtime/src/refresh.rs` | 刷新循环、账号变更取消与全量重拉 | 插件篇:440-453、系统规格:319-335 | 1 |
| `crates/core/plugins/infrastructure/configuration-and-feature-flags/src/plugin/feature_flags.rs` | Cordis 适配：发布四个服务、代次接纳、Profile 远程覆写 | 插件篇:14-30、插件篇:629-752 | 2 |
| `crates/core/contracts/core-contracts/src/config/profile.rs`、`crates/core/contracts/core-contracts/src/config/changes.rs` | `feature_flags` 字段、整表替换语义、热更新策略 | 插件篇:545-560 | 2 |
| `crates/core/plugins/infrastructure/configuration-and-feature-flags/src/manager.rs` | 启动覆盖层保留已接受的热更新字段 | 系统规格:364（US-07 跨重启保留策略） | 2 |
| `crates/core/bootstrap/src/service/runtime_plugins.rs`、`crates/core/bootstrap/src/service.rs` | 装配插件、身份发布器与内部评估入口 | 插件篇:841-856 | 2 |
| `crates/core/wire/core-wire/src/profile.rs`、`crates/core/bootstrap/src/service/hot_profile.rs`、`crates/core/contracts/core-sdk/src/profile_operator.rs` | Profile 管理响应在 wire 声明，bootstrap 从领域模型转换，SDK 负责调用 | 插件篇:904-910、开发视图 §23.4 | 2 |
| `crates/core/bootstrap/src/observability.rs` | OTLP 导出门控读取 `DISABLE_NONESSENTIAL_TRAFFIC` | 插件篇:1028、插件篇:925-930 | 4 |
| `crates/core/contracts/core-sdk/src/feature_flags.rs` | 客户端进程实例：复用、会话属性、退出清理 | 系统规格:243-251、系统规格:259-266 | 3 |
| `crates/core/contracts/core-sdk/src/bin/codeagent-client.rs`、`clients/tui/src/main.rs` | 无界面与 TUI 入口接入 | 系统规格:243-251 | 3 |
| 根 `Cargo.toml`、`Cargo.lock` | 固定独立 FlagHubSDK 仓的 Git 提交 | SDK 篇:38-113、插件篇:23-24 | 4 |
| `apps/server/tests/feature_flags.rs`、`apps/server/tests/local_service/hot_profile.rs`、`apps/server/tests/model_stream_signals/provider_metrics.rs` | Core 端到端：启动、账号切换、Profile 热更新、OTLP 门控 | 系统规格:356-367 | 1–4 |
| `clients/tui/tests/loopback/feature_flags.rs`、`crates/core/contracts/core-sdk/tests/loopback/feature_flags.rs` | 真实客户端进程端到端 | 系统规格:243-251、系统规格:364 | 3 |
| `crates/core/plugins/infrastructure/configuration-and-feature-flags/tests/plugin/feature_flags.rs` | Cordis 生命周期与求值链 | 插件篇:629-752、插件篇:440-453 | 2 |
| `docs/plugin-boundaries.md`、`docs/feature-flags-contract-audit.md` | 边界说明与契约对照 | 插件篇:976-983 | 4 |

### D1-1. 模块划分与依赖方向

共用逻辑放在 `crates/common/feature-flag-runtime`，只依赖 `core-contracts` 与 SDK；Cordis 适配留在插件的 `src/plugin/feature_flags.rs`；客户端经 `core-sdk` 取得 `ClientFeatureFlags`。备选是把运行时放进插件 crate，但 `docs/plugin-boundaries.md` 禁止客户端依赖插件与 Service 槽，TUI 与无界面入口将无法取得开关能力。

### D1-2. 单一运行时与四个服务

`FeatureFlagSdk`、`OverrideStore`、`AttributeStore`、`FeatureRegistry` 共享同一个 `Arc<FeatureRuntime>`，避免四处状态分叉。运行时以 `GenerationCancellation` 判活：退出后评估返回默认值、覆写与属性写入被忽略、订阅不再补发。备选是每个服务各自持有状态，会造成优先级链与属性表不一致。

### D1-3. 刷新循环与账号切换

一个循环承担首拉、账号变更与可选轮询。循环以 `biased` 的 `select!` 让账号变更优先于在途请求，变更时先用 `reload_cache` 从共享磁盘重新预热，再以当前令牌强制全量拉取；强制标记只在拿到 `Updated` 或 `Unchanged` 后清除，`Unavailable` 与 `Empty` 保持重试。备选是按插件篇的 destroy 加 init 重建实例，但 Cordis 代次内重建会丢掉订阅者，且设计本身要求销毁不清覆写与订阅，因此用同一实例内的循环替代。

### D1-4. 评估优先级链

顺序为会话覆写、进程覆写、Profile 远程覆写、FlagHub 本地评估、`FeatureRegistry` 注册默认值，最后回空值与 `Default` 来源。Profile 映射视为插件篇 §1.2 的 Remote 级：Core 的远程配置发布就是 Profile。`get_feature_value` 的显式默认值优先于注册默认值，与插件篇 §1.1.2 的调用方兜底一致。

### D1-5. Profile 映射的替换语义与持久化

热更新显式提交 `feature_flags` 时整表替换，提交空映射即清除全部覆写；启动覆盖层保留已持久接受的热更新映射，避免重启校验把已接受的值当作非法冻结字段拒绝。Profile 状态响应携带该映射，供运维客户端读取。

### D1-6. 进程入口与属性来源

Core、TUI、无界面客户端各自构造运行实例并预热同一磁盘文件，内存快照互不同步。`cli_version` 使用宿主产品版本，`client_type` 在启动时按入口环境计算，`session_id` 由会话入口写入，Core 的 `model_id` 与 `session_id` 按请求经 `get_feature_value_with` 传入而不写进程属性表。客户端重复初始化复用进程内实例，最后一个句柄退出时停止并等待刷新任务。

### D1-7. 可观测与门控

告警与初始化失败日志由 SDK 以一次性方式输出，Core 的日志过滤器包含其 target。OTLP 导出器在每次导出前读取 `DISABLE_NONESSENTIAL_TRAFFIC`，进程环境覆写表提供初值，退出前冻结最后一次判定供 provider 冲刷。

### D1-8. 文档冲突取舍

实验变体全零权重按 SDK 篇 §4.3 流程图跳过规则；`get_attribute_key` 在 SDK 内对未注册名称 panic，插件服务层返回 `UnknownFeatureAttribute` 错误；collector 返回 `Option<Value>` 表达降级。理由与出处见 `docs/feature-flags-contract-audit.md`。

### D1-9. 同步 master 后的接口复核

设计来源更新至 CodeAgentDesign `bbdbc8f`。两篇详细设计的接口条款与原 P1 基线相同。插件接口为 §3.1.6.6，SDK 接口为附录 §4.7、§6.5–6.7、§9.2、§10.1–10.6。

- 评估三入口继续使用 `FeatureFlagSdk`、`FeatureEvaluation` 与 `DeserializeOwned`。`OverrideStore` 的优先级和 Profile 的布尔映射保持既有契约。以 Cordis 代次和 watch revision 提供生命周期与通知，通过 `Result` 反馈未知属性。SDK 的凭据 setter 返回 `Result`，刷新返回 `RefreshOutcome`，供宿主区分后续动作。
- 适配器区分未知键与命中后解码失败。前者使用注册默认值，后者生成空的 `Default` 结果，使 `is_on` 返回 false，泛型取值使用调用方默认值。
- 插件的属性读写共享一张值表。冷启动匿名值保留空的 `w3Account` 和 `department`，没有 `userId`。后续身份变更先原子投影，再执行业务操作。登出清除账号字段。原生 Rust collector 的 unwind 转成 `None`，保留旧值并让其他 collector 继续执行。SDK 层按 §9.2 保持原有 `Option` 约定。
- Core、TUI、无界面客户端使用发布注入的 `CODEAGENT3_VERSION`，缺省时取宿主 crate 版本。启动配置 `FF_ENABLE_AUTO_REFRESH` 显式开启时采用默认 300 秒和一次固定抖动。显式宿主间隔优先。Core 的 5000 ms 调用约束继续由 SDK 默认值满足。
- 账号切换由 watch 优先取消旧请求。宿主的生产 SDK binding 在最终发布点取得当前代次读许可，许可持有至内存和磁盘更新结束，阻止已切换身份的旧响应提交。状态订阅只随实际发布推进。OTLP 退出前保留最后一次门控结果供 provider 冲刷。
- SDK 成功响应按字节上限流式读取。401 先走鉴权分支，仅告警一次，且不读取错误体。显式正数超时使用指定值。保存组索引区分已存在但不支持的组和不存在的组。前者不匹配，后者保留规格规定的 fail-open。

## Risks / Trade-offs

- [两个进程同时写缓存文件] → 每次写入用带 PID 与随机段的临时文件再重命名；内存快照只在启动与账号变更时读盘，磁盘竞争不影响已加载的评估。
- [账号切换时旧请求迟到] → `select!` 取消旧 future，SDK 在缓存提交阶段同时检查活跃标志和账号代次。
- [Profile 整表替换误删其他键] → 与 RFC 7396 删除语义一致，运维接口返回确认字段列表 `feature_flags`。
- [非法覆写表 JSON 静默失效] → 设计要求"设了但没生效"而非报错；启动日志不输出该变量内容。

## Test Design

### 接口复核新增矩阵

| 行为 | 前置 | 期望值及设计依据 |
|---|---|---|
| 属性读写和失败隔离 | 已登录并具备一个故障 collector 和一个正常 collector | setter/get/delete 作用于同一张表，故障保留旧值，其他值刷新，登出清除账号字段（插件篇 755–828） |
| 产品版本与轮询入口 | 注入非默认发行版版本，显式打开进程配置 | 定向规则使用发行版值；默认关闭，显式开启时用 300 秒，宿主设置优先（插件篇 944、1011，系统规格 226–230） |
| 最终发布围栏 | HTTP 返回非空配置后，宿主拒绝旧代次许可 | 本次刷新保持原快照，内存与磁盘不被旧响应覆盖（插件篇 440–453，系统规格 259–266） |
| SDK HTTP | 401 声明超限响应体；配置正数超时超过默认值 | 401 仍归类为鉴权失败，超限 200 不解析，显式超时保留（SDK 篇 346、664–693、1254） |
| 保存组 | 同一规则分别使用未知类型但存在的组、缺失组 | 直接与缓存求值一致。前者回默认值，后者规则命中（SDK 篇 484–499） |

### 测试策略

- 单元测试: 契约类型无独立单测，行为全部经集成测试覆盖。
- 集成测试: `apps/server/tests`、`clients/tui/tests`、`crates/core/contracts/core-sdk/tests`、插件 `tests/plugin`，以真实回环 FlagHub 后端与真实进程验证。

### Spec → Test 映射

| 行为 | 前置 | Test Function | Type | 期望值 |
|------|------|---------------|------|--------|
| 未知键与失败路径回默认值 | 缓存无该键 | `feature_flags_follow_core_startup_and_account_changes` | sdv | `eval_feature("missing").source == Default`，`get_feature_value("missing", 7) == 7` `[插件篇:644-649]` |
| 覆写优先级 Session > Process > Remote | 三个级别对同一键设值 | `evaluates_injected_and_published_overrides_before_cached_rules_and_defaults` | sdv | 依次清除后来源从 Session 变 Process、Remote、Force `[插件篇:739-749]` |
| 布尔判定只认规范真值 | Process 覆写为字符串 "1" | 同上 | sdv | `is_on == false`，`get_feature_value == "1"` `[插件篇:1007]` |
| 注册默认值与显式默认值 | 注册 `registered=true` 后评估 | 同上 | sdv | `is_on == true` 且来源 `Default`；`get_feature_value(.., false) == false` `[插件篇:873-883]` |
| 请求级属性不污染进程属性 | 注册模型采集器返回 m1 | 同上 | sdv | 默认评估模型 m1，带请求属性评估为请求模型，采集器失败保留 m1 `[插件篇:808-818]` |
| 未注册属性名报错 | 查询 `modelId` | 同上 | sdv | 返回 `UnknownFeatureAttribute` `[插件篇:830-839，系统规格:268-275]` |
| 启动预热并首拉 | 磁盘有 Old 部门缓存，远端版本 9 | `feature_flags_follow_core_startup_and_account_changes` | sdv | 首拉前 `department_targeted == true`，修订号 1，落盘版本 9 `[系统规格:321-326]` |
| 账号切换取消旧请求并全量重拉 | 首拉挂起时发布新身份 | 同上 | sdv | 旧响应不落盘；修订号 2 时 `disk_only == true`，修订号 3 时请求带 `X-Auth-Token: second`，`department_targeted` 来源 Force `[系统规格:334]` |
| 切换后不可达继续全量重试 | 首次重拉返回 Unavailable | `account_changes_retry_the_full_refresh_until_a_snapshot_is_confirmed` | sdv | 下一次轮询 `account_changed == true`，Unchanged 后恢复普通轮询 `[系统规格:328-333]` |
| 任务启动前已换账号 | 挂载后立刻发布新身份 | `account_update_before_first_poll_uses_new_credential_and_full_reload` | sdv | 首次轮询携带新令牌且 `account_changed == true` |
| 可选轮询与代次退出 | 间隔 300 秒，首拉挂起 | `optional_fixed_interval_polls_and_dispose_cancels_pending_io` | sdv | 269 秒内无轮询、331 秒内有；dispose 后旧刷新结果无人接收 `[插件篇:440-446]` |
| 代次退出后拒绝评估与发布 | 服务停止 | `feature_flags_follow_core_startup_and_account_changes` | sdv | 评估来源 Default，订阅关闭，发布器返回 false |
| Profile 热更新整表替换 | 修订 1 提交 `flag: true, companion: true` | `feature_flag_profile_updates_and_clears_survive_core_restart` | sdv | 评估来源 `Override(Remote)` 且为 true，状态响应含该键 `[插件篇:545-560]` |
| 整表替换删除未列出的键 | 修订 2 只提交 `flag: false` | 同上 | sdv | `companion` 来源回到 Default，状态响应只含 `flag`；重启后仍为 Default |
| 空映射清除并跨重启保留 | 提交 `{}` 后重启 | 同上 | sdv | 来源回到 Default；`flag: true` 重启后仍为 true |
| 非法覆写表 JSON 视为无覆写 | 子进程设置 `CODEAGENT3_INTERNAL_FC_OVERRIDES` 为截断 JSON | `invalid_process_overrides_fall_back_to_remote_defaults` | sdv | `process_override` 来源 `RemoteDefault`，`structured` 回调用方默认值 `[插件篇:1032]` |
| 远端响应体超过上限 | 上限 16 字节，配置体超过上限 | SDK `oversized_configuration_bodies_are_rejected_as_unavailable` | sdv | 版本信封仍可读，配置按不可用返回 `None` |
| OTLP 门控 | 配置 `DISABLE_NONESSENTIAL_TRAFFIC: true` | `flaghub_configuration_controls_otlp_on_the_normal_server_entry` | sdv | 正常服务入口不导出 `[插件篇:1028]` |
| TUI 与 Core 独立刷新并共享缓存 | 终端在 Core 首拉挂起时订阅 | `terminal_and_core_refresh_independently_and_share_the_disk_cache` | sdv | 终端写出版本 2 后 Core 修订号不变、评估不读回；新实例预热即命中 `[系统规格:234-241]` |
| 客户端重复初始化复用实例 | 两次 `start` | 同上 | sdv | 会话属性共享；首个句柄退出不影响第二个；最后一个退出后订阅关闭 |
| 无界面命令不被刷新阻塞 | 版本接口永不响应 | `headless_command_finishes_while_flaghub_refresh_is_pending` | sdv | 命令成功退出且不写缓存文件 `[系统规格:243-251]` |

## Review Focus

1. 首次拉取挂起时切换账号，且磁盘缓存已被另一进程替换：旧响应不得落盘，新实例应立即能判定磁盘新增键。由 `feature_flags_follow_core_startup_and_account_changes` 覆盖。
2. 新身份的重拉先 Unavailable 后 Unchanged：强制全量标记应清除，后续轮询仍带新令牌。由 `account_changes_retry_the_full_refresh_until_a_snapshot_is_confirmed` 覆盖。
3. 两个进程对同一缓存文件并发写：磁盘为最后一次成功刷新，双方内存快照互不覆盖。由 `terminal_and_core_refresh_independently_and_share_the_disk_cache` 覆盖。
4. `CODEAGENT3_INTERNAL_FC_OVERRIDES` 为非法 JSON 或非对象：期望无覆写且不 panic。由 `invalid_process_overrides_fall_back_to_remote_defaults` 以子进程设置非法 JSON 覆盖；"非对象"取值经 `process_overrides()` 中 `serde_json::from_str(...).ok()` 同一路径处理，不另写用例。
5. 代次退出瞬间的在途评估与发布：评估回默认、发布返回 false、订阅关闭。由 `feature_flags_follow_core_startup_and_account_changes` 覆盖。
