## 1. Cordis 本地文件服务

文件范围见 `design.md` 的文件结构表。

- [x] 1.1 编写创建冲突和旧配置拒绝的回归测试并确认 RED — anchor: crates/core/plugins/infrastructure/fs/tests/plugin.rs::only_one_writer_can_replace_the_same_observed_version
- [x] 1.2 实现五个本地原语的契约与 Cordis 服务，清理范围外的接口、实现及配置 — anchor: ../CodeAgentContracts/crates/fs-contracts/src/services/file_system.rs::FileStore
- [x] 1.3 接通 Core 启动至退役的端到端用例和相关文档，验证独立装配与文件行为 — anchor: crates/core/bootstrap/tests/integration/file_system.rs::startup_profile_mounts_local_file_service_until_shutdown
- [x] 1.4 运行 OpenSpec 与 RustBot 验证并清理已替代的持久化产物 — anchor: openspec/changes/fs-local-baseline-p1/design.md
