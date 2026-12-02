# Core 特性开关 P1 测试设计

## 测试设计决策

- 按决策表验证求值回退、三层覆写、轮询开关和遥测门控。测试因子每次只改变相关来源，避免结果由未预期的优先级决定。
- 用状态迁移覆盖首次拉取、切换、重试和退出。用已预热的真实缓存区分首次通知、再预热和远端发布。
- Profile 使用两键、单键和空表检验集合边界。
- 用成功、超限和 401 响应区分 HTTP 的类型分支。保存组覆盖存在但不支持及缺失两类，比较直接评估与缓存结果。

## 测试分层

| 层级 | 验证范围 |
| --- | --- |
| Unit | 类型化求值和归因、畸形数据回退、首拉开始前的账号切换 |
| Integration | Cordis 服务与属性、Core 启动配置、确定时钟下的轮询与账号重试、旧账号发布拒绝、SDK HTTP 分类与快照提交 |
| E2E | Core 正常入口的发行版本、Profile 运维请求、OTLP、真实 Core 对回环 FlagHub 后台 |

## 隔离策略

- 用独立子进程注入环境变量，避免测试并行时改变共享的进程环境。各场景使用独立的 `HOME` 和已规范化的临时路径。
- FlagHub 和 OTLP 测试使用回环地址。显式阻塞响应直到测试放行，以区分就绪和刷新。
- 测试主动推进 Tokio 暂停时钟来验证轮询边界，不等待实际的五分钟轮询。
- 版本定向用两次构建验证，分别不设置 `CODEAGENT3_VERSION` 和注入与宿主 Cargo 包版本不同的值。运行时设置此变量不能替代重新构建。

## 风险与权衡

- 各因子取能区分行为的代表值，由 Core 正常入口测试覆盖发行版本定向与服务装配。
- 账号延迟响应通过端到端场景验证，最终提交许可通过受控的拒绝发布场景检验。Core 启动和账号切换时的磁盘缓存由真实文件和订阅修订共同验证。
- 测试通过 Core 身份发布入口触发切换，通过回环后台验证传输。企业登录提供方、业务插件消费、TUI 和无界面客户端本地开关及跨进程缓存验收留待后续交付。
- 任务按 Core 与独立 FlagHubSDK 发布标签 `v0.1.4` 的可运行函数名追溯。范围收敛前的验收保留在历史审查和测试记录中。

## 源码对齐记录

| 能力 | 入口与位置 |
| --- | --- |
| 评估与属性 | `crates/core/contracts/core-services/src/base/feature_flags.rs` 的 `FeatureFlagSdk`、`OverrideStore`、`AttributeStore`、`FeatureRegistry`，插件集成测试公开这些服务 |
| 刷新 | `configuration-and-feature-flags/src/feature_flags/process.rs` 的 `config_from_process`、`src/feature_flags/refresh.rs` 的 `run`、SDK 的 `Client`，以及正常 Core 入口中的 OTLP 门控 |
| 身份 | `identity-and-credentials/src/enterprise.rs` 解析启动身份，由 `AccountIdentityPlugin` 提供给 Core 装配与测试 |
| Profile | `apps/server/tests/local_service/hot_profile.rs` 验证授权更新与读取，`crates/core/contracts/core-sdk/src/profile_operator.rs` 解析状态 |
