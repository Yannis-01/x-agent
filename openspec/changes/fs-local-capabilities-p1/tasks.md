## 1. 公共契约、本地提供方与 Core 集成

- [x] 1.1 核对契约仓 18 项签名、服务委托、回执、资源句柄及 Profile 默认值，运行契约仓回归。文件: CodeAgentContracts/crates/{fs-contracts,configuration-and-feature-flags-contracts}。
- [x] 1.2 实现本地 18 项语义并验证并发、部分成功、混合行尾、链接和取消。文件: crates/core/plugins/infrastructure/fs。
- [x] 1.3 贯通真实 Core 启停入口，按返回版本执行编辑、补丁、移动和目录项删除，核对停机后的可观察状态。文件: crates/core/bootstrap/tests/integration/file_system.rs。
- [x] 1.4 验证工具分工、Profile 透传和全目标编译，并修复已定位的 ShellKind 测试比较。文件: crates/core/plugins/tools-and-extensions/{tool-fs,tool-fs-search,tool-shell/tests/powershell_foreground.rs}、crates/core/bootstrap/src/service/runtime_plugins/file_system.rs、crates/core/plugins/infrastructure/configuration-and-feature-flags。
