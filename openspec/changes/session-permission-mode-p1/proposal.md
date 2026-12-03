## Why

已交付的权限框架将会话初始化与切换分开，查询未建立的会话会返回 SessionNotFound，尚未实现默认模式读取和 plan 前置模式恢复。用户已逐项确认新的会话权限模式行为，需要先形成可评审、可交给开发的设计。

## What Changes

本次只交付设计文档，实施任务全部保持未开始；不表示已获准修改 Rust 实现。

- **BREAKING**：取消独立 create_session_permission_mode；set_session_permission_mode 接收可选目标模式，同时承担新增与修改，并返回会话权限状态。
- 查询未命中时建立内存记录，初始化与显式选择的处理见 design.md。
- 补充 pre_plan_mode 和独立恢复操作；显式切换目标与恢复操作分开。
- 会话模式变化只写本插件内存，配置只用于初始化读取。
- 保留当前可信 scope、模式扩展发现、状态版本和高级授权 compare-and-set 契约；调整服务包装和调用者以适应新签名。
- 明确清理、并发提交、错误、迁移和验收方案。

## Capabilities

### New Capabilities

- `session-permission-mode`：会话权限模式的内存管理、配置初始化、切换、plan 恢复和清理。

### Modified Capabilities

无已发布的 openspec/specs 条目。本 change 补充 permission-framework-p1 的目标设计，原 change 继续描述当前框架交付状态。

## Impact

目标代码属于现有 authorization-and-approval L2 crate，不新增插件或 crate。公共业务契约位于 core-contracts，Service 包装位于 core-services，实现位于 permission_evaluate/session_permission_mode.rs，装配位于 plugin/permission_evaluate.rs。

真实工具事件、配置插件自身实现、六种模式的判断算法、规则、审批状态机和工具执行不在本 change 的实现写集中。权限从配置插件提供的 ConfigService/SettingsProvider.get_merged_settings 读取合并配置，不新增权限专用的配置提供端口；提供方尚未交付的 Rust 契约列为依赖。后续各模块仍逐项对齐后再统一安排开发。
