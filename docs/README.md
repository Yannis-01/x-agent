# CodeAgent 设计文档索引

文档按主题合并维护，减少重复引用和交叉修改成本。

## 开发入门

- [CodeAgent 开发指南](developer-guide.md)（代码归属、Cordis 接入、调试与验证；区分当前流程和后续改造建议）
- [CodeAgent 功能开发 SOP](development-sop.md)（需求、编码、接线、测试与提交验收）
- [rust-cordis 问题与临时方案跟进](cordis-followups.md)（问题归因、负责人反馈、workaround 和正式能力迁移闭环）

## 总体架构

- [插件目录与依赖边界](plugin-boundaries.md)

- [CodeAgent 架构设计](codeagent-architecture.md)
- [cordis-rs 运行时设计](plugin-runtime-architecture.md)
- [架构与治理](architecture-and-governance.md)

## 详细设计

- [详细设计与接口契约](detailed-design-and-contracts.md)
- [编码前详细设计索引](detailed-design-index.md)
- [接口与协议详细设计](detailed-design-contracts-protocols.md)
- [持久化详细设计](detailed-design-persistence-recovery.md)
- [插件、安全与运维详细设计](detailed-design-plugin-security-operations.md)
- [插件系统](plugin-system.md)
- [客户端与交互](client-and-interaction.md)
- [持久化与恢复](persistence-and-recovery.md)
- [安全与隐私](security-and-privacy.md)
- [运维与交付](operations-and-delivery.md)
- [工程质量](engineering-quality.md)

## 文档关系

以 [目标系统逻辑视图](codeagent-architecture.md#35-系统逻辑视图) 和 [ADR](architecture-and-governance.md#架构决策记录) 为准。服务端运行模块直接接入 `cordis-rs`。最小 Agent Kernel 执行核心可独立运行，生产由 `KernelPlugin` 接入。应用编排负责能力替换、组合和 Turn 版本固定，`PluginManagerPlugin` 与 Worker / WASI Host 协作管理第三方插件。

[插件运行时架构](plugin-runtime-architecture.md) 定义生命周期和 Service 语义，[开发视图](codeagent-architecture.md#372-开发视图) 记录当前生产接线。服务端当前使用自研 `cordis-rs`。专题文档中标注「当前实现」的内容可用于核对现有行为，标注「目标」的内容用于迁移和验收。

方案对比和历史备选保留在架构与治理文档中，最终决策以架构决策记录为准。

## Rust Cordis

公开接口与教程统一从 [API 与 Tutorial](rust-cordis-api/index.html) 阅读；插件设计与加载方式见 [框架指南](cordis-plugin-guide.md)。

- [Cordis 底座详细设计](rust-cordis-detailed-design.md)（Plugin、Context、Service、Event、Effect 的内部数据结构、调用与清理流程）
