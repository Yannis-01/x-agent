# 特性开关契约对照

对照来源为 CodeAgentDesign `bbdbc8f` 的《详细设计-内核-基础设施-附-特性开关SDK》（下称 SDK 篇）、《详细设计-内核-基础设施-04-特性开关》（下称插件篇）和《系统设计-内核-基础设施-特性开关》（下称系统规格）。当前 P1 交付 Core 的插件、独立于登录的项目级刷新及公开 Profile 传输。根 `Cargo.toml` 固定团队仓 `rit-cac/CodeAgent-Flaghub-SDK` 的发布标签 `v0.1.4`，由 `Cargo.lock` 记录对应提交。该版本包含接口修复 `c8d1ff7` 和第二轮测试 `eaa46c4`。账号定向、账号令牌兼容及登录生命周期消费留待身份域契约就绪后交付。TUI 和无界面客户端的本地开关能力留待后续交付。

结论列的含义：一致表示签名与行为均按文档实现；等价表示实现形式不同但语义相同；有意差异表示文档字面与实现不同且已在 SDK README 记录理由；待消费方表示条款归属尚未交付的业务插件。

## SDK 篇

本表对应独立 SDK 的公共契约，包含 SDK 对账号令牌的兼容能力。Core 宿主使用项目密钥。

| 条款 | 要求 | 实现与证据 | 结论 |
|---|---|---|---|
| §2.1 | sdk/cache/refresher/evaluator/api/hash_bucket/attribute_store/attribute_registry/error 九个模块 | 同名文件；定向在 `evaluator/targeting.rs`，§3 类型在 `model.rs`；无聚合入口，调用方直接导入 `attribute_registry`/`attribute_store` | 一致 |
| §3.1 | 评估引擎数据结构 | `model.rs` 与 `evaluator.rs` 同名字段，`EvalResult.value` 为 String | 见有意差异 3 |
| §3.2–3.3 | payload 与缓存类型 | `FeatureFlagCacheData` 是 `ConfigPayload` 的别名，线格式沿用设计 | Rust 类型形状有差异 |
| §3.4 | SdkInitOptions / FeatureFlagApiClientOptions / RefresherOptions | 字段逐一对应 | 一致 |
| §3.5 | 哈希版本 2、超时 5000、间隔 300000、`~/.cac` 缓存、FNV 常量 | `DEFAULT_HASH_VERSION`、`DEFAULT_TIMEOUT_MS`、`DEFAULT_INTERVAL_MS`、`default_cache_path` | 一致 |
| §4.1–4.3 | 规则顺序、enabled 缺省 false、未知类型跳过、实验单源与兜底 | `evaluator.rs`；`tests/evaluator.rs` | 一致 |
| §4.4 | 14 个操作符及数组语义 | `evaluator/targeting.rs`；条件表测试 | 一致 |
| §4.5–4.7 | all/any/none、保存组、缺失保存组视为命中 | `unsupported_saved_groups_do_not_match_but_missing_groups_still_do` 对照直接、缓存和 SDK 求值 | 已对齐 |
| §4.8 | 评估异常表 | 除"全零权重"一行外逐行一致 | 见冲突 1 |
| §4.9 | evaluate_feature、match_condition、match_conditions、match_saved_group、match_saved_group_targeting、targeting_matches | `lib.rs` 导出同名同参函数 | 一致 |
| §5 | v1 SHA-1 与 v2 SHA-256+FNV，默认 v2 | 三组参考向量测试 | 一致 |
| §6.1–6.4 | 两个端点、Bearer 优先于 X-Auth-Token、304、空 data 为 null | `api.rs`；`tests/feature_flag_api.rs` | 一致 |
| §6.5 | 401 一次性告警及文案 | 状态优先于错误体大小检查。见 `unauthorized_status_takes_precedence_over_the_response_body_limit` | 已对齐 |
| §6.6 | 超时、非 JSON、非数字版本、304、空对象均返回 None | `tests/feature_flag_api.rs`；响应体超过 `MAX_RESPONSE_BYTES` 同样返回 None（见有意差异 6） | 一致 |
| §6.7 | fetch_version / fetch_config / set_auth_token / set_sdk_key | 读取入口兼容。凭据 setter 返回 `Result<(), InitError>`，拒绝非法凭据时保留旧值 | setter 签名有差异 |
| §7.1–7.4 | 覆写、内存、磁盘三级回退；构造时预加载；原子写 | `cache.rs`、`sdk.rs`；`tests/cache.rs`、`tests/sdk.rs` | 一致 |
| §7.5 | 缓存文件格式与字段顺序 | `ConfigPayload` 字段序加两空格缩进；keyName 回填 | 一致 |
| §7.6 | 空特性表守卫位于刷新层 | `RefreshDriver::fetch_and_publish`；空载荷测试 | 一致 |
| §7.7 | PID 后缀临时文件 | 附加随机段 | 有意差异 5 |
| §7.8 | 缓存异常表 | 缺文件时保留内存快照 | 有意差异 4 |
| §7.9 | FeatureCache 十二个方法 | 全部存在 | 一致 |
| §8.1–8.5 | 触发点、start 幂等、固定抖动、check_and_refresh、降级策略 | `refresher.rs`；`tests/refresher.rs` | 一致 |
| §8.6 | 防重入、不可达、版本未变、空载荷、304 | 同上与 `tests/comprehensive.rs` | 一致 |
| §8.7 | ConfigRefresher API | `start` 返回 Result，`check_and_refresh` 返回 `RefreshOutcome`，宿主可识别可用性与鉴权状态 | 返回值有差异 |
| §9.1–9.4 | 统一值表、collector 返回 None 保留旧值、11 个属性键、进程隔离 | `attribute_store.rs`、`attribute_registry.rs`；`tests/sdk.rs` | 一致 |
| §9.5–9.6 | 未注册键 panic；八个属性函数 | 全部存在 | 一致 |
| §10.1 | init 流程 | `sdk.rs`；`tests/comprehensive.rs` | 一致 |
| §10.2 | eval_feature 流程 | `sdk.rs`；`tests/sdk.rs` | 一致 |
| §10.3 | on_refresh 补发与取消订阅 | `tests/sdk.rs` 覆盖取消前后两种顺序 | 一致 |
| §10.4 | boolean/number/string/json/unknown 转换与回退 | `EvalResult::decoded_value`；`tests/sdk.rs` | 一致 |
| §10.5 | 主入口异常表 | 测试覆盖重复 init、无 userId、未知键、覆写、JSON 失败、重复 destroy | 一致 |
| §10.6 | 十三个主入口 API 与单例 | 全部存在 | 一致 |
| §10.7 | 日志清单 | 文案逐条对齐，target 为 `codeagent_feature_flags` | 一致 |
| §13 | 配置默认值 | 自动刷新关闭、五分钟、无密钥、无用户 | 一致 |
| 附录 | 九个测试文件 | 全部存在 | 一致 |

## 插件篇

| 条款 | 要求 | 实现与证据 | 结论 |
|---|---|---|---|
| §1.1 | FeatureFlagSDK 三入口，失败回默认值 | Cordis 发布 Rust 类型 `FeatureFlagSdk`。畸形远端数据使 `is_on` 返回 false，泛型值使用调用方默认值 | 行为对齐，Rust 类型名有差异 |
| §1.1.3 | EvalResult 的 value/value_type/source/variant/experiment_id | `core-contracts::FeatureEvaluation` | 一致 |
| §1.2 | OverrideStore set/clear/get_override，Session 大于 Process 大于 Remote | 同上测试逐级验证 | 一致 |
| §1.3 | AttributeStore 七个方法 | 共享值表支持设置、读取、删除和采集。原生 collector unwind 时保留旧值 | 行为对齐，collector 和未知属性签名见冲突 2–3 |
| §1.3 调用方 | 七项静态属性快照 | Core 采集平台、包类型、发行版本、入口、客户端类型和操作系统版本。账号属性的自动采集延期 | Core 启动属性已接入 |
| §1.4 | init/destroy 幂等、失败降级、不阻塞启动 | `configuration-and-feature-flags/src/feature_flags/` 管理进程内状态及后台刷新。Cordis 装配服务及取消刷新，SDK 提交前检查代次是否已撤销 | Core 启动与退出已接入，登录重建延期 |
| §2、§5 | 无独立 HTTP；配置响应含 feature_flags 映射 | `Profile.feature_flags` 随授权的 Profile 状态返回，使用服务端与 SDK 共享的 `core_wire::profile::ProfileStatus` | 一致 |
| §4 | FeatureRegistry 注册与注销 | 已发布为第四个类型化 Service；插件测试 | 一致 |
| §3.1.6.7 | 告警一次性；sdkKey 不写日志 | SDK 刷新层与 API 层各一次性标志；凭据 header 标记 sensitive | 一致 |
| §3.1.6.7 | 遥测属性清单 | SDK 提供 11 键注册表，Core 支持请求级 `model_id` 和 `session_id` | Core 接入范围见系统规格 13 |
| §3.1.6.10 | 环境变量与属性来源 | 密钥三级链、地址链、覆写表懒解析。构建时注入 `CODEAGENT3_VERSION` 用于产品版本规则，缺省取宿主包版本 | 已对齐 |
| §4 开关清单 | agent_teams、todo_v2、gap_footer 等由消费方注册 | agent_coordination、task_management、context_assembly 在 Core 中仍是预留 L2 | 待消费方 |
| §3.1.6.10 集中门控 | AGENT_TEAMS、ENABLE_TASKS 等由消费方读取后注入 | 同上 | 待消费方 |

## 系统规格

| 功能特性 | 要求 | 结论 |
|---|---|---|
| 5 | 本地覆写优先、通知可取消、晚注册补发、销毁不清覆写与订阅 | 一致 |
| 7 | 5 秒超时、双通道鉴权、401 一次性告警、空配置守卫 | Core 使用项目密钥的 Bearer 鉴权。缺钥时离线，远端不可用时保留快照或走默认值。账号令牌兼容接入延期 |
| 8 | 定时刷新默认关闭，5 分钟加一次性 ±10% 抖动 | `FF_ENABLE_AUTO_REFRESH=true` 显式开启，宿主的间隔设置优先 |
| 9 | 三级读取、原子写、读写失败静默 | Core 启动时从磁盘预热。固定 SDK 实现原子写及读写失败降级。跨进程客户端缓存验收延期 |
| 10 | 三条初始化路径非阻塞幂等，就绪先于初始化完成 | Core 入口通过 Cordis 管理刷新，远端请求挂起时服务可就绪。TUI 和无界面客户端启动行为延期 |
| 11 | 密钥三级链、FF_API_BASE_URL 只影响开关后台 | 一致 |
| 12 | 登录后重建、无界面退出销毁 | Core 在代次撤销时结束刷新。账号变更重建及无界面客户端退出行为延期 |
| 13 | 11 个属性、collector 降级、client_type/model_id/session_id 语义 | Core 通过启动环境设置 `client_type`，按请求传入 `model_id` 和 `session_id`，支持 collector 降级。客户端本地属性和 Core 登录态属性的自动采集延期 |
| 14 | 环境变量覆写表懒解析一次，非法 JSON 视为无覆写 | 一致；`invalid_process_overrides_fall_back_to_remote_defaults` 以子进程验证 |
| US-06/07/09/10 | 规则评估、离线缓存、启动不阻塞、程序化接口 | Core 正常启动、Cordis 服务、Profile 与固定 SDK 公共 API 测试覆盖对应 Core 路径 |
| US-08 | 换账号重建 | 待身份域接入 |

## 文档内部冲突与取舍

1. 实验变体全为零权重：SDK 篇 §4.3 流程图与系统规格功能特性 4 规定 totalWeight 为 0 时跳过规则，§4.8 表却写"兜底返回最后一个变体"。实现取流程图，回退默认值；正权重存在但累计边界未命中时返回最后一个变体。
2. get_attribute_key 对未注册名称：SDK 篇 §9.5 与系统规格功能特性 13 要求报错以防拼写静默失败，插件篇 §1.2.7 写"返回空字符串或默认值"。SDK 内 panic；Cordis 服务层返回 `UnknownFeatureAttribute` 错误，不在插件边界 panic。未采用空字符串方案。
3. collector 返回类型：插件篇 §1.2.3 写 `Box<dyn Fn() -> Value>`，SDK 篇 §9.2 明确决定用 `Option<Value>` 表达降级。取 SDK 篇。

## 有意差异

1. `ConfigPayload` 的映射使用 BTreeMap，保证缓存文件与 reload 比较的确定性。
2. `ConfigRefresher::start` 无 Tokio 运行时时返回 `Err(NoRuntime)`。
3. `EvalResult.value` 为 String，未命中以空串加 `EvalSource::NotFound` 表示。
4. `FeatureCache::load_disk` 在文件缺失或损坏时保留当前内存快照。
5. 临时文件名为 `feature-flag-cache.json.{pid}.{random}.tmp`。
6. 配置响应体上限 `MAX_RESPONSE_BYTES`（16 MiB，可经 `FeatureFlagApiClientOptions::max_response_bytes` 调整）。两份设计均未规定上界，按编码契约对远端输入的要求补上；按 `Content-Length` 预检并在读取后复核，超限按不可用处理。
7. SDK 与 Core 中所有 `Mutex`/`RwLock` 在锁中毒时恢复内部状态继续使用；`evaluator`/`targeting` 不含 `unreachable!`。保留的三处 panic（未注册属性名、SHA-1 前 4 字节、时间格式常量）均有 `PANIC-SAFETY` 说明。
8. 编码契约要求 crate 根加 `#![warn(missing_docs)]`，而 bot-gate 的 doc-check 以 forbid 级运行 rustdoc，两者冲突（E0453）。取门禁为准，不加该属性；全部公开项已有 `///` 文档。

订阅通过 watch revision 表示快照发布。Core 通过 `Client::refresh_with_guard` 在 SDK 提交前检查当前 Cordis 代次是否已撤销。

## Core 验证入口

插件单元和集成测试覆盖类型化求值、启动属性、项目鉴权和代次退出。Core 服务入口测试覆盖离线预热、项目密钥后台首拉、缺钥离线、Profile 覆写和 OTLP。独立模拟后台的 Core 验收执行六个适用场景，账号令牌回退用例保留在独立仓。Profile 的 SDK 传输回归校验原公开协议。实现与测试入口见 [测试任务](../openspec/test-spec/feature-flags-test-spec/test-tasks.md) 和 [插件边界](plugin-boundaries.md#特性开关)。

合入主线 `3cbd8ef` 后，配置与特性开关插件 109 项测试通过。Core 服务层 14 项定向用例通过，包含无项目密钥时忽略旧账号令牌与缓存身份资料的验收。以重建的 `codeagent-server` 对接模拟 FlagHub，6 项端到端用例和 5 项后台契约通过。依赖边界 49 项测试与 OpenSpec 严格校验通过。

## 历史验收（登录解耦前）

收敛 Core 范围并合入主线 `03bb394` 后，配置与开关插件、身份与凭据插件及 wire 共通过 121 项 Rust 测试。服务启动与状态、Profile、恢复和 FlagHub OTLP 门控通过 23 项定向测试。用重新构建的 `codeagent-server` 对接独立模拟后台，7 项端到端和 5 项后台契约测试通过。macOS 测试使用 `TMPDIR=/private/tmp`，满足存储层对临时目录路径的校验。

额外执行完整的 `provider_metrics` 测试组时，两项既有制品工具用例在启动时返回 `ENOENT`。主线存储实现以本机不存在的 `/resources/storage` 为扫描起点。FlagHub OTLP 门控用例单独复跑通过。

## 历史接口复核验证（范围收敛前）

默认包版本与注入产品版本的正常入口均完成 Core 定向测试。Cordis 插件、共享运行时、SDK、TUI、无界面客户端、Profile 与 OTLP 回归通过。独立模拟 FlagHub 驱动重新构建的 Core 服务，7 个端到端场景通过。Core 整个被测包集合的行覆盖率低于门槛，P1 源文件与测量细节见 [第二轮测试](../openspec/test-spec/feature-flags-test-spec/gap-report-round-2.md)。

## 历史初版验证

SDK 仓：`cargo fmt --check`、`cargo clippy --locked --all-targets -- -D warnings`、`cargo test --locked`（15 个集成测试与 README 示例）、`cargo +1.89.0 check`；`bot-gate run deep` 报告 `status=passed`（exit 0，schema 1.3.3）：fmt/check/clippy/test/doc-test/doc-check/supply-chain/coverage/metric 全部通过，行覆盖 94.7%，miri 与 sanitizer 通过，valgrind 按平台跳过。

Core：工作区 Clippy、分层与布局检查、Rust Cordis API 文档检查、依赖门禁均通过。全工作区 `cargo test --locked --offline --workspace --all-targets --no-fail-fast` 共 281 个目标，1925 项通过、4 项按既有标记跳过；唯一失败项 `write_lock::blocked_resume_keeps_suspended_turn_and_replay_starts_it_once` 是 SQLite 写锁下的 WebSocket 恢复超时，在改动前的基线上同样失败，与特性开关无关。独立仓 `tools/flaghub-server` 提供常驻内存的 FlagHub 后台，其 `tests/codeagent_e2e.rs` 驱动真实 `codeagent-server` 二进制验证 7 个场景（启动拉取与落盘、重启后版本比较、挂起后台不阻塞就绪、不可用/空配置/超限保留缓存、密钥错误只告警一次、账号令牌鉴权、Profile 覆写热更新与跨重启），全部通过。对 `codeagent-flaghub-sdk`、`codeagent-feature-flag-runtime`、`codeagent-plugin-configuration-and-feature-flags` 运行 `bot-gate run deep`：fmt/check/clippy/doc-check/coverage（行 85.3%）/miri/sanitizer 与六个自定义布局任务通过；`metric` 步骤因 bot-gate 1.4.2 向 bot-metric 1.4.0 重复传 `--package` 而失败（BM402），按包单独运行均通过。
