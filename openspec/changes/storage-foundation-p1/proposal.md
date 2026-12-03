## Why

用户级目录和多个项目目录都需要数据库、JSONL 和普通文件存取。为避免业务存储各自实现连接、写入队列和持久化，需要一个不解释业务内容的 `StoragePlugin` 统一提供三类基础能力。

本变更承接已确认的[系统设计](../../../../CodeAgentDesign/system_spec/内核/基础设施/系统设计-内核-基础设施-存储模块.md)，本轮仅生成可供逐项评审的开发文档，不执行 Rust 实现。审阅顺序：本文件 → `design.md` → `specs/` → `tasks.md`。

## What Changes

- 规划一个类型化 `StorageService`，集中提供 DB、JSONL、File 三类能力；上层决定内容、位置和介质组合。
- 规划资源登记、冲突操作协调、有界接纳、取消后收束及插件代次排空。
- DB 接收字段、主键及索引的结构化声明，提供受管理数据库借用、记录增删改查、筛选分页、计数、完整读改写及同库组合操作事务；操作内容由调用方决定，基础层负责全部提交或全部回滚，首版不开放任意 SQL 或批量 SQL。
- JSONL 对完整写入并同步的记录返回成功，提供同文件单写者、合批、屏障和关闭；本次追加失败先尝试恢复原长度并同步，确认恢复后允许后续独立请求，恢复无法确认则隔离，不自动重试失败内容。新追加前独占处理历史未完成尾行并同步；普通读取不改文件，中间损坏报错，保留显式修复接口。
- File 提供完整覆盖写、有界读取和幂等删除，覆盖成功前完成所需同步。
- 按用户已确认的决定独立登记 `infrastructure/storage`，同步目录、元数据和门禁基线。首版在一个实现 crate 内通过三个后端接口独立装配，共享资源协调，为后续拆分保留边界。
- 将行为场景映射到测试和实现任务，未决项阻断相应实施。

## Capabilities

### New Capabilities

- `storage-resources`: 多位置资源、共享协调、有界接纳、代次与资源生命周期。
- `storage-file`: 普通文件完整覆盖、有界读取、存在性及删除。
- `storage-jsonl`: 持久追加、合批回执、屏障、读取和尾部修复。
- `storage-database`: 受管理数据库借用、声明执行、结构化读写与原子更新。

### Modified Capabilities

无。不改变现有 CLI 变更或已有会话持久化接口的要求。

## Impact

- 公共层：`../CodeAgentContracts/crates/storage-contracts/src/storage/`、`../CodeAgentContracts/crates/storage-contracts/src/services/storage.rs`，及其模块导出。
- 新增实现位置已确认：`crates/core/plugins/infrastructure/storage/`，逻辑身份 `storage`，包名 `codeagent-plugin-storage`；三个介质模块保留在一个 crate 内。
- 工程集成：Workspace、锁文件、逻辑插件清单、生成器及对应目录检查基线；准确写集见 `design.md`。
- 依赖：沿用 Tokio；rusqlite 使用当前仓库的 0.32 系列，正式依赖和平台辅助 API 在设计中核对。没有安装额外运行时或引入另一种异步执行器。
- 文档：实现后由原有脚本生成 Rust API 参考，当前产物是待实现设计，不是已存在 API 的并行清单。
- 其他活跃变更：`cli-framework-flags-p1` 为独立 CLI 规划；不修改它的文档和任务。共同涉及的 Workspace 和生成索引在实施时核对最新版本。
- 不包含：四个业务 Store、业务 schema、去重/图片处理、会话双写、备份恢复策略、现有数据库迁移和 HTTP 接口。

## Review State

用户已逐项审阅并授权在一致性复核通过后启动 `rb-apply`。实现进度记录在任务清单，三平台验证依据实际运行结果报告。

StoragePlugin 独立登记，首版覆盖 Windows、Linux、macOS 的本机磁盘。SQLite 使用自身事务锁，JSONL 采用单写者租约和默认 5 秒的可配置占用等待，File 采用同目录原子替换。DB 提供结构声明、CRUD、筛选分页、计数、完整更新和同库组合事务。已有表不兼容时报告冲突并保留原数据。JSONL 当前追加失败时尝试恢复和同步，结果无法确认时隔离。新追加前在独占控制下清理未完成尾行，普通读取只核验完整行。具体机制见 [DSH 对照](reference-audit.md) 与 [实施验收](design.md#实施验收事项)。
