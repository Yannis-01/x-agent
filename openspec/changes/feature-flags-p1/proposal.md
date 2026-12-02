## Why

CodeAgentDesign 的《详细设计-内核-基础设施-04-特性开关》和《系统设计-内核-基础设施-特性开关》要求内核以 `configuration_and_feature_flags` 插件提供统一的开关决策能力，包括 FlagHub 规则评估、三级本地覆写、属性定向、磁盘缓存和非阻塞刷新。本阶段在 Core 的 Cordis 底座实现这些能力，开关在未登录时即可使用。账号定向与登录生命周期接入留待身份域契约就绪后交付。TUI 与无界面客户端的进程内开关初始化和求值留待后续交付。

## What Changes

- `configuration_and_feature_flags` 插件新增特性开关部分，发布四个类型化 Cordis 服务：`FeatureFlagSdk`、`OverrideStore`、`AttributeStore`、`FeatureRegistry`。查值链为会话覆写、进程覆写、Profile 远程覆写、FlagHub 本地评估、注册默认值。
- 刷新任务归 Cordis 代次管理。Core 启动时同步预热磁盘缓存。有 FlagHub 项目密钥时异步首拉并可显式开启轮询，缺少项目密钥时使用已有缓存、覆写和默认值。
- Profile 的 `feature_flags` 映射作为远程配置覆写，经授权的 Profile 热更新接口替换整张映射、提交空映射即清除，跨服务重启保留，并随 Profile 状态响应返回。
- OTLP 导出器通过 `DISABLE_NONESSENTIAL_TRAFFIC` 消费评估结果。
- Core 依赖独立团队仓 `rit-cac/CodeAgent-Flaghub-SDK` 的发布标签 `v0.1.4`，由 SDK 承担 HTTP 契约、缓存、规则求值、刷新与告警。Cordis 适配留在插件。

## Capabilities

### New Capabilities

- `feature-flags/evaluation`: 统一求值链与三个扩展点（评估入口、覆写注入、属性采集）以及默认值注册的可观察行为。
- `feature-flags/refresh-lifecycle`: 启动预热、项目级鉴权、后台刷新与代次退出的可观察行为。
- `feature-flags/profile-overrides`: Profile `feature_flags` 映射的热更新、清除、重启保留与状态响应。

### Modified Capabilities

无。

## Impact

同步 master 后重新核验插件篇 §3.1.6.6 和 SDK 篇的公共接口。P1 交付产品版本定向、轮询、属性读写及代次退出。固定 SDK 包含超时、鉴权错误分类和保存组兼容修复。保留现有 Rust 调用签名、Profile wire 结构和正在使用的 Cordis 服务名。

- Core 的开关运行状态、求值和刷新绑定归 `configuration-and-feature-flags/src/feature_flags/`。SDK 以独立仓的发布标签引入，锁文件固定解析提交。
- Profile 管理响应的传输 DTO 归 `core-wire`，沿用现有 HTTP 字段和 SDK 的公开类型名称。
- 受影响契约：`core-contracts::feature_flags`、`core-services::base::feature_flags`、`Profile.feature_flags`。
- Core 装配与入口涉及 `crates/core/bootstrap/src/service/runtime_plugins.rs`、`observability.rs`、`service.rs` 和 `service/hot_profile.rs`。
- 行为依据与有意差异见 `docs/feature-flags-contract-audit.md`。
