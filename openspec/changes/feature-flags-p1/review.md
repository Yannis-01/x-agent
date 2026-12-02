# 审查记录

以下审查基于收敛为 Core-only 之前的实现。文中 SDK 快照、共享运行时、客户端路径和覆盖结果均对应各轮当时的版本。当前实现与测试入口见 [设计](design.md) 和 [测试任务](../../test-spec/feature-flags-test-spec/test-tasks.md)。

审查范围：工作区未提交修改中 tasks.md `文件:` 行点名的文件；SDK 快照按独立仓 v0.1.1 的提交内容审查。需求权威为本 change 的 specs，设计地图为 design.md，编码契约与扫描项取 RustBot `rust-coding-contract.md`、`audit-checklist.md`、`design-audit-checklist.md`。

## Round 1 — CHANGES_REQUESTED

### Blocking

- **B1 [实现] 生产路径锁中毒即 panic。** 依据 编码契约 §1.4、审查清单 §1.4；Core `crates/core/bootstrap/src` 对锁中毒一律映射为错误且零处 `lock().unwrap()`。实现位置：SDK 快照 `cache.rs:50,60,65,77,87,101,118,126,135,149,153,158,162,178,199`、`sdk.rs:85,92,123,130,148,153,157,162,187,200,208,220,231`、`api.rs:90,95,113`、`refresher.rs:54,69,131,138,199`、`attribute_store.rs:30,34,38,44,50,56,66,114`；Core `crates/common/feature-flag-runtime/src/state.rs:86,97,102,114,118,132`（含 `[level_index(level)]` 下标）；`crates/core/contracts/core-sdk/src/feature_flags.rs:32`。修复方向：锁中毒时恢复内部状态继续使用，覆写表改为命名字段去除下标。
- **B2 [实现] `unreachable!`、无说明的 `expect`/`panic!`。** 依据 编码契约 §1.4。SDK `evaluator.rs:195`、`evaluator/targeting.rs:263,277`；`api.rs:148`、`cache.rs:276`、`hash_bucket.rs:10`；`attribute_registry.rs:77`（panic 由 SDK 篇 §9.5 授权，但须有 `// PANIC-SAFETY:` 说明）。`hash_bucket.rs` 的 `wrapping_mul` 回绕是 FNV 规范语义，契约要求注释说明。
- **B3 [实现] 远端配置响应无大小上界。** 依据 编码契约 §1.3、审查清单 §1.3。SDK `api.rs::json` 直接对响应体反序列化，恶意或异常后端可迫使进程按响应体积分配。修复方向：声明常量上界，按 `Content-Length` 预检并在读取后复核，超限按不可用处理。

### Major

- **M1 [设计][测试] 非法覆写表场景没有测试。** spec `feature-flags/evaluation` 的"非法覆写表"场景在 design.md Test Design 映射表无行；Review Focus 第 4 条声称由 `evaluates_injected_and_published_overrides_before_cached_rules_and_defaults` 覆盖，但该测试经 `FeatureFlagsConfig.process_overrides` 直接注入映射，从未解析环境变量，输入不构成条目条件（Misunderstood）。修复方向：以子进程设置非法 JSON 的端到端用例覆盖，并补映射行。
- **M2 [设计] `attributes` 聚合模块是 glob 重导出。** SDK `lib.rs` 中该模块无独立语义，命中审查清单 §3 机械拆分。修复方向：删除聚合入口，调用方改用 `attribute_registry`/`attribute_store`。
- **M3 [实现] `let _ =` 静默丢弃无说明。** 依据 编码契约 §3.1。`crates/core/contracts/core-sdk/src/feature_flags.rs:94`（已取消任务的 JoinHandle）、`crates/core/bootstrap/src/observability.rs:125`（OnceLock 重复绑定）、SDK `cache.rs::save`（写盘失败按设计静默）。修复方向：逐处注释意图。

### Minor

- **m1 [测试]** Profile 整表替换只用单键断言，"其他原有键不再生效"未验证。
- **m2 [实现]** 测试命名前缀与全英文注释约定未采用；Core 的 AGENTS.md 与既有代码风格优先，记录不修改。
- **m3 [实现]** 被触及文件中的既有 `expect`/`unreachable!`（`hot_profile.rs:350`、`codeagent-client.rs:176`、`clients/tui/src/main.rs:91`、`observability.rs:108`）不属本变更引入。

### 考虑过但放过

- `clear_all_for_tests` 是无 cfg 门控的 pub（审查清单 §2.2）：SDK 篇 §9.6 明确列为公共 API，设计授权，放行并记录。
- 既有代码中的 `expect`/`unreachable!`（m3）：范围外。
- `FeatureCache::load_disk` 缺文件保留快照、`ConfigRefresher::start` 返回 Result：已在 SDK README 记录为有意差异。
- 单一异步运行时（审查清单 §4.3）：全部为 Tokio，无命中。
- unsafe 块：无。

### 已覆盖需求 → 测试

评估入口回默认值、三级覆写优先级、布尔真值、注册默认值、请求级属性、未注册属性名 → `evaluates_injected_and_published_overrides_before_cached_rules_and_defaults`、`feature_flags_follow_core_startup_and_account_changes`；启动预热、账号切换、轮询与退出、OTLP 门控 → `feature_flags_follow_core_startup_and_account_changes`、`account_changes_retry_the_full_refresh_until_a_snapshot_is_confirmed`、`account_update_before_first_poll_uses_new_credential_and_full_reload`、`optional_fixed_interval_polls_and_dispose_cancels_pending_io`、`flaghub_configuration_controls_otlp_on_the_normal_server_entry`；Profile 热更新、清除、重启、状态响应 → `feature_flag_profile_updates_and_clears_survive_core_restart`；客户端非阻塞、复用、共享缓存 → `terminal_and_core_refresh_independently_and_share_the_disk_cache`、`headless_command_finishes_while_flaghub_refresh_is_pending`。

## Round 2 — APPROVED

复审对象为修复后的工作区：SDK 快照升级为独立仓 v0.1.2（提交 838bcb3，含 39bf91e），Core 侧对应修改与新增测试。逐条核对 Round 1 的结论如下，证据行号以当前快照为准。

### Round 1 发现项核对

| 编号 | 结论 | 证据 |
|---|---|---|
| B1 | ADDRESSED | SDK `api.rs`、`cache.rs`、`refresher.rs`、`sdk.rs`、`attribute_store.rs` 与 Core `feature-flag-runtime/src/state.rs`、`core-sdk/src/feature_flags.rs` 共 44 处锁改为 `unwrap_or_else(PoisonError::into_inner)`；对 `(lock\|read\|write)().unwrap()` 的扫描在上述文件零命中。`state.rs` 覆写表改为 `OverrideStores { session, process, remote }` 命名字段，`level_index` 与数组下标删除。 |
| B2 | ADDRESSED | SDK `src/` 中 `unreachable!` 零命中：`evaluator.rs` 实验分支改为返回 `None`，`evaluator/targeting.rs` 的 `Numeric`/`Invalid` 文本匹配返回 `false`。保留的三处 panic 点均有 `// PANIC-SAFETY:` 说明（`attribute_registry.rs:77`、`hash_bucket.rs:10`、`cache.rs:292`）；`hash_bucket.rs:16` 注释说明 `wrapping_mul` 是 FNV-1a 规范语义。 |
| B3 | ADDRESSED | `api.rs:22` 声明 `MAX_RESPONSE_BYTES = 16 MiB`，`FeatureFlagApiClientOptions.max_response_bytes` 可调整。`send()` 按 `Content-Length` 预检（`api.rs:191-196`），`json()` 按块读取并在累计超过上限时立即停止（`api.rs:239-258`），超限返回 `Unavailable`。复审时发现首个修复版本先 `bytes()` 读满再复核长度，省略 `Content-Length` 的响应可绕过预检；已在 838bcb3 改为分块读取。`tests/feature_flag_api.rs::oversized_configuration_bodies_are_rejected_as_unavailable` 同时覆盖带 `Content-Length` 与分块两条路径。 |
| M1 | ADDRESSED | 新增 `apps/server/tests/feature_flags.rs::invalid_process_overrides_fall_back_to_remote_defaults`：子进程以截断 JSON 设置 `CODEAGENT3_INTERNAL_FC_OVERRIDES`，断言 `process_override` 来源为 `RemoteDefault`、`structured` 回调用方默认值。design.md 映射表补"非法覆写表 JSON"一行，Review Focus 第 4 条改为引用该测试并说明"非对象"取值走同一解析路径。 |
| M2 | ADDRESSED | SDK `lib.rs` 删除 `pub mod attributes`；Core `feature-flag-runtime` 的 `state.rs`、`process.rs`、`lib.rs` 改为直接导入 `attribute_registry`/`attribute_store`；`flaghub_sdk::attributes` 在工作区零命中。 |
| M3 | ADDRESSED | `core-sdk/src/feature_flags.rs:94`（已取消任务的 JoinError 为预期结果）、`observability.rs:125`（门控只绑定一次）、SDK `cache.rs:219`（§7.8 写盘失败静默）均补注释。 |
| m1 | ADDRESSED | `hot_profile.rs` 增加 `profile-hot-companion-flag`：修订 2 只提交 `flag: false`，断言 `companion` 来源回到 Default、状态响应只含 `flag`，并在重启后再次断言。 |
| m2 | 记录，不修改 | 沿用 Core AGENTS.md 与既有代码风格。 |
| m3 | 记录，不修改 | 既有 `expect`/`unreachable!` 不属本变更引入。 |

### Round 2 新增检查

- 分块读取引入 `reqwest::Response::chunk()`，未新增运行时依赖；`tokio-stream` 仅作为 SDK 测试的开发依赖，Core 快照不含 SDK 锁文件，Core 锁文件沿用已有的 0.1.18。
- 分块上限判断在追加到缓冲区之前执行，缓冲区大小严格不超过上限加一个网络分片。
- `OverrideStores::at`/`at_mut` 两个 `match` 与 `OverrideLevel` 三个变体一一对应，新增变体时编译器会报错。

### 门禁结果

SDK 仓：`cargo fmt --check`、`cargo clippy --locked --all-targets -- -D warnings`、`cargo test --locked`（15 个集成测试）、README doctest、`cargo +1.89.0 check --locked --all-targets` 全部通过。

Core：`cargo fmt --all -- --check`、工作区 Clippy `-D warnings`、`check_plugin_boundaries`、`check_test_layout`、`check_ssot_layout`、`check_cordis_layers`、`generate_core_plugin_catalog --check`、`build_api_reference --check`、依赖门禁（0 阻断、7 复审项）全部通过。全工作区测试结果见下方"验证"。

### 已覆盖需求 → 测试（Round 2 增量）

非法覆写表 JSON 视为无覆写且不 panic → `invalid_process_overrides_fall_back_to_remote_defaults`；远端响应体超过上限 → SDK `oversized_configuration_bodies_are_rejected_as_unavailable`；Profile 整表替换删除未列出键 → `feature_flag_profile_updates_and_clears_survive_core_restart`。

## Round 3 — rb-verify（bot-gate deep）

按 RustBot 工作流在审查通过后执行 `/rb-verify`。SDK 是独立交付物，先对独立仓运行 `bot-gate run deep --project FlagHubSDK`（无 `botgate.toml`，使用内置默认 profile；`doctor` 报告 deep 就绪，valgrind 在 macOS 不支持）。

### 第一次运行：exit 1，report.status = failed

| 步骤 | 结果 | 说明 |
|---|---|---|
| clippy（阻断） | failed `lint-failed` | bot-gate 的 max lint 策略启用 `clippy::default_numeric_fallback`（restriction，`-W`），60 处命中：`evaluator.rs` 的 `1.0`/`0.0` 覆盖率字面量、`hash_bucket.rs` 的 `hash >> 32` 位移量、测试夹具中 `json!(2)` 一类整数与浮点字面量。 |
| doc-check（阻断） | failed `missing-docs` | rustdoc 以 deny 级 `missing_docs` 检查，公开 API 共 125 项无文档，其中 `model.rs` 95 项（payload 结构与字段）、`sdk.rs` 22 项。 |
| 其余 | 通过 | fmt、check、test、doc-test、supply-chain、coverage（行 94.7%、函数 96.3%）、miri、sanitizer、metric。 |

这两项是编码契约的明文要求（§"pub 项有 `///`"；不允许 `#[allow]` 绕过 lint），属真实缺口，不是门禁误报。

### 修复（独立仓提交 611d485，标签 v0.1.3）

- 为全部公开项补 `///` 文档，并引用 SDK 篇对应章节；`model.rs` 的字段文档说明 wire 名与缺省语义。
- 数值字面量全部写出类型后缀（`1.0_f64`、`hash >> 32_u64`、`json!(2_u64)`），不加任何 `#[allow]`。
- 编码契约要求 crate 根加 `#![warn(missing_docs)]`，但 bot-gate 的 doc-check 以 forbid 级运行 rustdoc，两者冲突（E0453：forbid 不能降级为 warn）。取门禁为准，不加该属性；门禁本身已以更严格的方式覆盖同一要求。

### 第二次运行：exit 0，report.status = passed

`bot-gate report validate` 通过（schema 1.3.3）。9 个阻断步骤全部 passed；miri 与 sanitizer（非阻断）passed；valgrind 按平台 skipped。结构度量：平均文件 171 行（阈值 550）、平均函数 10.3 行（阈值 30）、平均圈复杂度 2.23（阈值 5）、重复率 0、unsafe 密度 0。`todo!()` 扫描零命中。

### Core 侧

Core 快照同步至 v0.1.3（24 个文件逐字节一致，`UPSTREAM` 记录 611d485）。SDK 源码改动只有文档与字面量后缀，Core 的特性开关定向测试、工作区 Clippy 与静态门禁在同步后重跑，结果见最终验证记录。

对 Core 运行 `bot-gate run deep --project . -p codeagent-flaghub-sdk -p codeagent-feature-flag-runtime -p codeagent-plugin-configuration-and-feature-flags`，沿用 Core 自己的 `bot-gate.toml`（pr profile、排除 test/doc-test/supply-chain、doc-check 为 warn、六个自定义布局任务）。

第一次运行 exit 1：`clippy` 在插件测试 `tests/plugin/feature_flags.rs` 有 6 处 `default_numeric_fallback`（本变更引入，已改为 `7_u64`/`4_i64` 一类显式后缀）；`metric` 失败为 BM402，bot-gate 1.4.2 把三个 `-p` 展开成三个 `--package`，而 bot-metric 1.4.0 不接受重复的 `--package`，属工具间参数不兼容（`command-failed`，修机器不修代码）。同时 `doc-check` 以 warn 策略报出 `feature-flag-runtime` 35 个公开项无文档，已补齐；剩余 20 项位于插件 crate 既有的 `manager.rs`/`lib.rs`，不属本变更。

最终运行（report validate 通过，schema 1.3.3）：fmt、check、clippy、doc-check、coverage（行 85.3%、函数 86.6%、区域 81.5%，阈值 70%）、ssot-layout、plugin-catalog、test-layout、schema-contracts、proto-contracts、plugin-boundaries 全部 passed；miri 与 sanitizer（非阻断）passed；valgrind 按平台 skipped；`metric` 仍因 BM402 failed。为取得同一范围的度量证据，按包分别运行 `bot-gate run metric --no-custom -p <pkg>`，三个包均 `status=passed`：平均文件 171/119/87 行（阈值 550）、平均函数 10.3/11.0/7.2 行（阈值 30）、平均圈复杂度 2.23/2.31/1.97（阈值 5）、重复率 0、unsafe 密度 0。

## 最终验证记录

| 对象 | 门禁 | 结果 |
|---|---|---|
| SDK 仓 v0.1.3 | `bot-gate run deep` | `status=passed`，exit 0；9 个阻断步骤、miri、sanitizer 全部通过；行覆盖 94.7% |
| SDK 仓 v0.1.3 | fmt / clippy `-D warnings` / test / doctest / MSRV 1.89 | 通过；15 个集成测试 |
| Core 快照 | 与 `git archive v0.1.3` 逐字节比对 | 24 个文件一致，`UPSTREAM` = 611d485 |
| Core | `cargo fmt --check`、工作区 Clippy `-D warnings` | 通过 |
| Core | boundaries / test-layout / ssot / cordis-layers / catalog `--check` / API reference `--check` / 依赖门禁 | 全部通过；依赖门禁 0 阻断、7 复审项 |
| Core | 特性开关定向测试（server 2+1+1、plugin 4、core-sdk 1、tui 1、SDK 快照 15） | 全部通过 |
| Core | 全工作区 `cargo test --locked --offline --workspace --all-targets --no-fail-fast` | 281 个目标，1925 通过，1 失败（`write_lock::blocked_resume_keeps_suspended_turn_and_replay_starts_it_once`，基线同样失败），4 忽略 |
| Core（三 crate） | `bot-gate run deep` | 除 `metric`（BM402 工具不兼容）外全部 passed；度量按包单独运行均 passed |

## 合并 master 后接口复核

基线为 Core `1198ced` 与 CodeAgentDesign `bbdbc8f`。首轮结论为 `CHANGES_REQUESTED`。

| 层级 | 设计依据 | 原实现与复核 |
|---|---|---|
| 实现·主要 | 插件篇 §1.1 的解析失败降级 | `Binding::evaluate` 把远端值解码失败当作无匹配，导致已注册的 true 默认值生效。由 `malformed_remote_value_does_not_enable_a_registered_flag` 锁定。 |
| 实现·阻断 | 插件篇 §1.3 的异常隔离和属性读写 | `FeatureFlags` 的身份覆盖遮蔽 set/delete。collector unwind 传播到求值调用。分别由属性可读写和 panic 隔离回归锁定。 |
| 实现·主要 | 插件篇 §3.1.6.10 的版本属性，系统规格功能特性 8 | Core、TUI 和无界面入口把包版本传给 SDK，产品定向失效。正常宿主没有显式轮询开关。用自定义发行版本构建与进程配置子测试复现。 |
| 实现·阻断 | P1 账号切换规格的迟到响应和插件篇 440–453 | 原实现优先轮询 watch，最终内存/磁盘发布缺账号代次许可。使用 SDK 许可拒绝测试以及真实 Core binding 的旧版本 receiver 回归。 |
| 实现·主要 | SDK 篇 §4.6–4.7、§6.5、§13.5 | 已存在但不支持的保存组误走缺失组路径，超限 401 误走不可用分支，正数超时被 5000 ms 截断。三处均有外部可观察回归。 |

复核了 Profile 布尔映射、整表替换和跨重启读取。相关 wire 结构和调用入口与主线兼容。保留 Cordis 生命周期、属性 `Result` 与 `Option`、SDK 凭据 setter 的 `Result`、刷新 `RefreshOutcome`，差异及理由见 [契约对照](../../../docs/feature-flags-contract-audit.md)。

范围裁决。企业登录提供方、IDaaS 和业务插件消费接线属于既定的 P1 后续集成。Core 的请求级模型属性继续由业务调用传入。原生 collector 可以读写单个属性，回调不应递归触发同一个 collector。账号发布许可与同步磁盘写入共用临界区，临界区内没有异步等待。

### 第二轮接口复审

P1 公开行为复审为 `APPROVED`。实际 Core binding 收到有效旧身份响应时，原评估和磁盘字节保持不变。同一后端在当前身份下可以发布，测试绕开刷新 select 分支直接验证提交许可。属性接口和失效代次通过 Cordis 服务验证。发布版本、Profile wire、SDK 端点和响应处理均有测试证据。

SDK 结构化覆盖检查通过，行 95.78%、分支 82.69%。选择的 SDK 可运行变异最终检出 16/16。Core 运行时与 Cordis 开关适配源码行 94.87%、分支 91.94%。覆盖整个 Core 两 crate 的 BotGate 行检查为 87.05%，仍低于 90% 门槛。[测试差距](../../test-spec/feature-flags-test-spec/gap-report-round-2.md)
