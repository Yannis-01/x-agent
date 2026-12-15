## 1. 原生契约适配

- [x] 1.1 验证并完善工具改写、调用关联、权限合并和清理。文件: hook-management/src/plugin/tool_runtime.rs、core/bootstrap/tests/integration/declarative_hooks.rs、hook-management/tests/settings_integration.rs
- [x] 1.2 对照实际发布的业务契约实现可用适配，为缺失的生产端或消费端添加接缝注释。文件: hook-management/src/plugin.rs、hook-management/src/plugin/*.rs、hook-management/src/{exec,config,lifecycle,merge}/**、hook-management/Cargo.toml、Cargo.lock、hook-management/tests/**
- [x] 1.3 更新已满足与缺失映射并运行相关验证。文件: hook-management/event-compatibility.zh.md、hook-management/README*.md

