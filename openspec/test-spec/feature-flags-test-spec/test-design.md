# Core 特性开关 P1 测试设计

## 测试设计决策

- 按决策表验证求值回退、三层覆写、轮询开关和遥测门控。测试因子每次只改变相关来源，避免结果由未预期的优先级决定。
- 用状态迁移覆盖首次拉取、轮询和退出。用已预热的真实缓存区分首次通知和远端发布。
- Profile 使用两键、单键和空表检验集合边界。
- 用成功、超限和 401 响应区分 HTTP 的类型分支。保存组覆盖存在但不支持及缺失两类，比较直接评估与缓存结果。

## 测试分层

| 层级 | 验证范围 |
| --- | --- |
| Unit | 类型化求值和归因、畸形数据回退 |
| Integration | Cordis 服务与属性、Core 启动配置、确定时钟下的轮询和代次退出、项目鉴权、SDK HTTP 分类与快照提交 |
| E2E | Core 正常入口的发行版本、项目密钥与缺钥离线降级、Profile 运维请求、OTLP、真实 Core 对回环 FlagHub 后台 |

## 隔离策略

- 用独立子进程注入环境变量，避免测试并行时改变共享的进程环境。各场景使用独立的 `HOME` 和已规范化的临时路径。
- FlagHub 和 OTLP 测试使用回环地址。显式阻塞响应直到测试放行，以区分就绪和刷新。
- 测试主动推进 Tokio 暂停时钟来验证轮询边界，不等待实际的五分钟轮询。
- 版本定向用两次构建验证，分别不设置 `CODEAGENT3_VERSION` 和注入与宿主 Cargo 包版本不同的值。运行时设置此变量不能替代重新构建。

## 风险与权衡

- 各因子取能区分行为的代表值，由 Core 正常入口测试覆盖发行版本定向与服务装配。
- 首拉挂起与成功刷新通过 Core 端到端场景验证。Core 启动使用的缓存由真实文件和订阅修订共同验证，独立 SDK 验证拒绝发布许可的处理。
- 回环后台验证项目 Bearer 鉴权。有继承登录令牌且缺少项目密钥的场景验证 Core 离线求值。登录域接入、业务插件消费、TUI 和无界面客户端的本地开关及跨进程缓存验收留待后续交付。
- 任务按 Core 与独立 FlagHubSDK 发布标签 `v0.1.4` 的可运行函数名追溯。范围收敛前的验收保留在历史审查和测试记录中。

## 源码对齐记录

| 能力 | 入口与位置 |
| --- | --- |
| 评估与属性 | `crates/core/contracts/core-services/src/base/feature_flags.rs` 的 `FeatureFlagSdk`、`OverrideStore`、`AttributeStore`、`FeatureRegistry`，插件集成测试公开这些服务 |
| 刷新 | `configuration-and-feature-flags/src/feature_flags/process.rs` 的 `config_from_process`、`src/feature_flags/refresh.rs` 的 `run`、SDK 的 `Client`，以及正常 Core 入口中的 OTLP 门控 |
| Profile | `apps/server/tests/local_service/hot_profile.rs` 验证授权更新与读取，`crates/core/contracts/core-sdk/src/profile_operator.rs` 解析状态 |
