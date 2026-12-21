# CodeAgent 文档

系统架构、系统规格和跨模块契约由 CodeAgentDesign 维护。本仓文档面向运行、开发和维护。

## 开发入门

- [CodeAgent 开发指南](developer-guide.md)（代码归属、插件接入、本地调试与验证）
- [CodeAgent 功能开发 SOP](development-sop.md)（需求、实现、检查与交付）
- [模型错误分类和现场排查](model-error-design.md)
- [模型调用接入指南](model-inference-usage.md)（权限模式旁路、AgentLoop 主流程和上下文窗口）

## 使用和维护 CodeAgent

- [Core 实现与协议入口](codeagent-architecture.md)
- [本机运行、持久化恢复与发行](operations-and-delivery.md)
- [业务插件目录与依赖边界](plugin-boundaries.md)
- [产品 CLI 框架](cli-framework.md)
- [工程质量与测试布局](engineering-quality.md)
- [SSE 事件总线实现与恢复协议](sse-event-bus.md) · [交付审查](sse-event-bus-review.md) · [交付清单](sse-event-bus-todo.md) · [静默 fork 的事件可见性](silent-fork-event-visibility.md)

## 契约

Agent 核心插件与公共能力的声明在独立工程 [CodeAgentContracts](https://atomgit.com/rit-cac/CodeAgentContracts)，本仓通过默认分支的 git 依赖引入 `core-contracts`、`core-wire` 等契约 crate。契约变更合入默认分支后，本仓刷新 `Cargo.lock`。

## 开发 Cordis 插件

- [CodeAgent 业务插件开发课程](plugin-development/index.md)
- [Cordis 教程第七章：接入工具目录](plugin-development/cordis-tutorial-tools.md)

Cordis 框架是独立工程 [CodeAgent-Cordis](https://atomgit.com/rit-cac/CodeAgent-Cordis)，本仓通过默认分支的 git 依赖引入 `cordis-rs` 与 `cordis-plugin-sdk`，由 `Cargo.lock` 固定构建使用的提交。框架文档随框架仓库维护。

- [Rust Cordis 教程](https://atomgit.com/rit-cac/CodeAgent-Cordis/blob/master/docs/rust-cordis-tutorial.md) · [Rust Cordis API 参考](https://atomgit.com/rit-cac/CodeAgent-Cordis/blob/master/docs/rust-cordis-api/index.html)
- [Cordis 插件指南](https://atomgit.com/rit-cac/CodeAgent-Cordis/blob/master/docs/cordis-plugin-guide.md)
- [Cordis 已知问题和迁移跟进](https://atomgit.com/rit-cac/CodeAgent-Cordis/blob/master/docs/cordis-followups.md)

## 设计规格与历史追溯

- [CodeAgentDesign](https://atomgit.com/rit-cac/CodeAgentDesign/blob/main/README.md)
- [旧文档与现行设计的对照](detailed-design-index.md#设计内容对照)
