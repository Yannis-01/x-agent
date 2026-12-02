## Why

CodeAgentDesign 的《详细设计-内核-基础设施-04-特性开关》和《系统设计-内核-基础设施-特性开关》要求内核以 `configuration_and_feature_flags` 插件的形式提供统一的开关决策地基：远端 FlagHub 规则评估、三级本地覆写、属性定向、磁盘缓存和非阻塞刷新。Core 在本变更之前没有任何业务插件能取得这些能力，TUI 与无界面客户端也没有各自的进程实例。本变更把该设计落到 Cordis 底座上，并以 RustBot 四产物固定已交付实现的基线，供后续消费方接线与审查引用。

## What Changes

- `configuration_and_feature_flags` 插件新增特性开关部分，发布四个类型化 Cordis 服务：`FeatureFlagSdk`、`OverrideStore`、`AttributeStore`、`FeatureRegistry`。查值链为会话覆写、进程覆写、Profile 远程覆写、FlagHub 本地评估、注册默认值。
- 刷新任务归 Cordis 代次管理：启动同步预热 `~/.cac/feature-flag-cache.json`，后台首拉，可选轮询；账号身份变更时取消在途拉取、重新预热共享缓存并以新凭据全量拉取，直到快照被确认。
- Profile 的 `feature_flags` 映射作为远程配置覆写，经授权的 Profile 热更新接口替换整张映射、提交空映射即清除，跨服务重启保留，并随 Profile 状态响应返回。
- TUI 与无界面客户端各自持有进程内运行实例：重复初始化复用同一实例，最后一个句柄退出时停止刷新；FlagHub 响应挂起不阻塞进入会话或命令结束。
- OTLP 导出器通过 `DISABLE_NONESSENTIAL_TRAFFIC` 消费评估结果。
- Core 依赖独立 FlagHubSDK 仓的固定 Git 提交，由 SDK 承担 HTTP 契约、缓存、规则求值、刷新与告警。Cordis 适配留在插件。

## Capabilities

### New Capabilities

- `feature-flags/evaluation`: 统一求值链与三个扩展点（评估入口、覆写注入、属性采集）以及默认值注册的可观察行为。
- `feature-flags/refresh-lifecycle`: 启动预热、后台刷新、账号切换重建与代次退出的可观察行为。
- `feature-flags/profile-overrides`: Profile `feature_flags` 映射的热更新、清除、重启保留与状态响应。
- `feature-flags/client-runtime`: TUI 与无界面客户端进程内实例的复用、会话属性与退出清理。

### Modified Capabilities

无。

## Impact

同步 master 后重新核验插件篇 §3.1.6.6 和 SDK 篇的公共接口。补齐已交付 P1 的产品版本、轮询入口、属性读写和账号切换发布边界，并修复 SDK 的超时、鉴权和保存组求值偏差。保留现有 Rust 调用签名、Profile wire 结构和正在使用的 Cordis 服务名。

- 新增 Core 与客户端共用的 `crates/common/feature-flag-runtime`。SDK 作为独立仓的固定 Git 依赖。
- Profile 管理响应的传输 DTO 归 `core-wire`，沿用现有 HTTP 字段和 SDK 的公开类型名称。
- 受影响契约：`core-contracts::feature_flags`、`core-services::base::feature_flags`、`core_contracts::identity::AccountIdentity`、`Profile.feature_flags`。
- 受影响装配：`crates/core/bootstrap/src/service/runtime_plugins.rs`、`observability.rs`、`service.rs`、`service/hot_profile.rs`、`crates/core/contracts/core-sdk/src/feature_flags.rs` 及两个客户端入口。
- 行为依据与有意差异见 `docs/feature-flags-contract-audit.md`。
