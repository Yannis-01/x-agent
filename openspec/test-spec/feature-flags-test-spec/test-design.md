# 特性开关 P1 测试设计

## 测试设计决策

- 按决策表验证求值回退、三层覆写、轮询开关和遥测门控。测试因子每次只改变相关来源，避免结果由未预期的优先级决定。
- 用状态迁移覆盖首次拉取、切换、重试和退出。用已预热的真实缓存区分首次通知、再预热和远端发布。
- Profile 使用两键、单键和空表检验集合边界。客户端缓存使用两个真实进程检验内存快照的隔离。
- 用成功、超限和 401 响应区分 HTTP 的类型分支。保存组覆盖存在但不支持及缺失两类，比较直接评估与缓存结果。

## 测试分层

| 层级 | 验证范围 |
| --- | --- |
| Integration | 求值和属性、运行时启动配置、确定时钟下的轮询与账号重试、SDK HTTP 分类与快照提交 |
| E2E | Core 宿主版本、Profile 运维请求、OTLP、TUI 和无界面进程、真实 Core 对回环 FlagHub 后台 |

## 隔离策略

- 用独立子进程注入环境变量，避免测试并行时改变共享的进程环境。使用不同的 `HOME` 和已规范化的临时路径；只有同一跨进程场景内部共享缓存。
- FlagHub 和 OTLP 测试使用回环地址。显式阻塞响应直到测试放行，以区分就绪和刷新。
- 测试主动推进 Tokio 暂停时钟来验证轮询边界，不等待实际的五分钟轮询。
- 版本定向用两次构建验证，分别不设置 `CODEAGENT3_VERSION` 和注入与宿主 Cargo 包版本不同的值。运行时设置此变量不能替代重新构建。

## 风险与权衡

- 各因子取能区分行为的代表值，由少量实际启动入口测试覆盖装配，避免在每个进程重复验证相同的定时算法。发行版本规则的运行断言位于 Core，TUI 和无界面入口通过相同的注入版本语义装配。
- 账号延迟响应通过端到端场景验证，最终提交围栏通过可控的拒绝许可检验。进程间缓存用真实文件并观察内存修订。
- 实际企业登录提供方及业务插件消费不属于 P1。测试通过身份发布入口触发切换，通过回环后台验证传输。
- 任务按既有 Core 与 SDK 的可运行函数名建立追溯，沿用代码库的描述性命名和 `#[tokio::test]`。保留这些测试的历史证据及选择器。

## 源码对齐记录

| 能力 | 入口与位置 |
| --- | --- |
| 评估与属性 | `crates/core/contracts/core-services/src/base/feature_flags.rs` 的 `FeatureFlagSdk`、`OverrideStore`、`AttributeStore`、`FeatureRegistry`，插件集成测试公开这些服务 |
| 刷新 | `crates/common/feature-flag-runtime/src/process.rs` 的 `config_from_process`、`crates/common/feature-flag-runtime/src/refresh.rs` 的 `run`、SDK 的 `Client`，以及正常 Core 入口中的 OTLP 门控 |
| Profile | `apps/server/tests/local_service/hot_profile.rs` 验证授权更新与读取，`crates/core/contracts/core-sdk/src/profile_operator.rs` 解析状态 |
| 客户端 | `crates/core/contracts/core-sdk/src/feature_flags.rs` 的 `ClientFeatureFlags`，以及 TUI 和无界面二进制的主入口 |
