## Context

本文件记录首版开发设计。用户已授权在系统设计、规格及任务清单的一致性复核通过后执行实现任务。

范围和动机见 [proposal.md](proposal.md)。已确认：仅底层 StoragePlugin；DB/JSONL/File 三类能力；上层声明业务结构与位置；DB 完整读改写不交错；JSONL 成功回执代表持久化；基础首版不含业务版本/升级流程。重新核对 DSH 新版源码后的事实、对应关系和基础机制差异集中在 [reference-audit.md](reference-audit.md)。用户再次明确：基础能力对齐 DSH，内部不必拆得同样细，不关心业务模型；不以复制会话表作为基础层验收。容量及合批参数采用系统设计所列的可配置技术默认值。

分流：单 phase `storage-foundation-p1`。预估生产 Rust 约 4500 行：契约/适配约 650、资源与平台约 1400、File 约 450、JSONL 约 850、DB 约 1150；测试另计。三介质共用资源状态和代次，先以任务顺序分解，未因测试文件多而建立多 phase roadmap。实测规模超过估算时先重新分流，不能为遵守估算压缩必要代码。

Core 当前的清单已包含 `cli_flag_commands`。实现前重读 Workspace 和 Cordis 源码，避免覆盖同仓并行工作。

### 横切约定

策略: 自主设计
参考源: 已确认系统设计（下表 S）是行为依据；Harness 只作机制参考，不将其会话模型直接移植。

- 只开发基础能力。用户/项目目录、图片、会话及业务双写不进入底层。
- 公共契约在 Core contracts，Service 为具体类型；生产插件不能依赖其他业务插件的实现。
- Tokio 为唯一异步执行器；同步文件与 SQLite 操作不占 Tokio 工作线程。阻塞任务独占输入和在途许可。
- 同资源共享协调器，登记锁不跨 IO；不同资源允许并行。物理资源身份和模式不得仅靠字符串 PathBuf 判断。
- 关闭先停止接纳，已接纳操作收束到实际结果；旧 Arc/句柄不能在新代次复活。
- 不暴露连接，不自动重放有不确定结果的写入，不把成功回执早于同步。
- 全部 Rust 测试在 crate 同级 tests/；私有入口用 cfg/path，不使用 src 内联测试。用户 AGENTS.md 高于 skill 中旧的内联测试模板。
- 生成 API HTML 只由原有审计脚本维护；当前文档为未来行为规划。
- 运行证据只写忽略的 tmp/、target/ 或 CI 制品；持久文件清理须保留恢复和未结束评审所需内容。

### 知识路由

tags: [async]
routed_skills: [rust-async]

已读取 RustBot 路由配置、Send/Sync 与并发叶子。它们部分描述 ylong 差异，本项目沿用已有 Tokio，不因知识路由更换运行时。未直接实现 extern C ABI；平台代码如引入 unsafe，再消费 c-ffi 对应知识。

PB-A unavailable：bot-brain CLI 与本地 PB-A 图谱未发现；PB-C unavailable：参考仓未发现可查询图谱；PB-B 图谱未发现。继续以实际源码探索，未声称完成 DeepRust 依赖替代核验，也未安装或替换项目依赖。

### 依据索引

下文 S 代表绝对路径 `D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/基础设施/系统设计-内核-基础设施-存储模块.md`。测试依据使用实际路径和行区间；这些行号对应本轮生成时版本，系统设计修改时重新核对。

| 标识 | 路径或符号 | 用途 |
|---|---|---|
| S | 上述系统设计 :5-562 | 三介质边界和已确认不变量 |
| C1 | `crates/cordis/cordis-rs/src/plugin.rs::Plugin` | 当前 apply 使用 PluginRunContext |
| C2 | `crates/cordis/cordis-rs/src/resources.rs::PluginRunContext::defer` / `provide` | 清理与类型化发布 |
| C3 | `crates/core/plugins/infrastructure/core-primitives/src/plugin/factory.rs::Factory::activate` | 当前使用 context.plugin，不套用旧 PreparedPlugin 示例 |
| C4 | `crates/common/runtime-activity/src/lib.rs::DetachedWrites` / `DetachedWritePermit` | 已接纳写入的真实排空 |
| C5 | `scripts/check_ssot_layout.py::check_layout` | 实施前基线为 29 L2、22 MVP、7 reserved |
| H1 | `D:/codeDevelopment/rust/deepseek-harness/packages/storage/storage-json/src/atomic.ts::writeAtomic` | 文件同步与替换参考 |
| H2 | `D:/codeDevelopment/rust/deepseek-harness/packages/storage/storage-domain/src/domain.ts::KvTableImpl::update` | 完整更新顺序参考 |
| H3 | `D:/codeDevelopment/rust/deepseek-harness/packages/session/session-persistence-jsonl/src/storage.ts::JsonlSessionHandle` | 逐对象队列和回执参考 |
| H4 | `D:/codeDevelopment/rust/deepseek-harness/packages/session/session-persistence-sqlite/src/migrations/index.ts::prepareSchema` / `src/migrations/types.ts::Migration` | 会话专用 SQLite 的显式版本升级链；不能用通用 KV 无迁移概括整个 DSH |
| H5 | `D:/codeDevelopment/rust/deepseek-harness/packages/session/session-persistence-sqlite/src/sqlite.ts::SqliteStore::transaction` / `resources/sql/schema/v3.sql:4-85` | 字段、关系与事务执行参考；本次不复制会话表和原始连接接口 |

Harness 引用基于本轮重新核对的 841f76d3c51966375ebed9b25512ebce4ac02079，参考仓工作区无未提交变更；仅阅读既有测试断言，未运行 DSH 测试或把其输出当作 Rust oracle。S 的旧生命周期示例已按 C1/C2 改为 PluginRunContext/ctx.defer；仍是未实现示意，不是编译通过的声明。

## Goals / Non-Goals

**Goals:** 从公开 Service 验证三个介质闭环；资源和任务均有唯一生命周期所有者；实现任务具有精确文件和符号锚点；规格场景具有具体测试预期。

**Non-Goals:** 不接管原 session-management 主库，不修改其健康/迁移/恢复规则，不开发业务 Store、不增加 HTTP，不承诺跨数据库与文件的分布式事务。

## Decisions

### 文件结构

以下写集采用用户已确认的独立 storage L2 位置；实施按以下契约和平台方案推进。每行归属任务组 1；文件级任务和测试均包含在 tasks.md 的组头。描述符和 HTML 是生成产物，表中明确生成任务，禁止手改。

| 文件 | 职责 | 依据 | 归属任务 |
|---|---|---|---|
| `Cargo.toml` | 添加一个 workspace member | `specs/storage-resources/spec.md::Requirement: 类型化服务和范围` | 1 |
| `Cargo.lock` | 锁定受审依赖 | `specs/storage-resources/spec.md::Requirement: 类型化服务和范围` | 1 |
| `contracts/core-plugins.json` | 登记已确认的 storage L2 | `scripts/check_ssot_layout.py::check_layout` | 1 |
| `scripts/check_ssot_layout.py` | 同步已审查数量基线 | `scripts/check_ssot_layout.py::check_layout` | 1 |
| `scripts/tests/test_plugin_boundaries.py` | 新身份的目录门禁回归 | `scripts/check_ssot_layout.py::check_layout` | 1 |
| `scripts/tests/test_ssot_layout.py` | 重复身份回归按错误类别断言 | `scripts/check_ssot_layout.py::check_layout` | 1 |
| `docs/plugin-boundaries.md` | 同步逻辑归属 | `specs/storage-resources/spec.md::Requirement: 类型化服务和范围` | 1 |
| `../CodeAgentContracts/crates/core-contracts/src/plugin_descriptor.rs` | 由现有脚本生成目录表 | `scripts/generate_core_plugin_catalog.py::generate` | 1 |
| `../CodeAgentContracts/crates/core-contracts/src/lib.rs` | 导出 storage 契约 | `specs/storage-resources/spec.md::Requirement: 类型化服务和范围` | 1 |
| `../CodeAgentContracts/crates/storage-contracts/src/storage/mod.rs` | 契约导出 | `specs/storage-resources/spec.md::Requirement: 类型化服务和范围` | 1 |
| `../CodeAgentContracts/crates/storage-contracts/src/storage/backend.rs` | DatabaseOpener、DatabaseBackend、JsonlBackend、FileBackend 和共同 Future 类型 | `specs/storage-resources/spec.md::Requirement: 后端独立装配`、`specs/storage-database/spec.md::Requirement: 受管理数据库借用` | 1 |
| `../CodeAgentContracts/crates/storage-contracts/src/storage/types.rs` | DbValue/DbFilter/回调/句柄 | `specs/storage-database/spec.md::Requirement: 值和查询` | 1 |
| `../CodeAgentContracts/crates/storage-contracts/src/storage/error.rs` | 稳定错误与执行阶段 | `specs/storage-resources/spec.md::Requirement: 有界接纳` | 1 |
| `../CodeAgentContracts/crates/storage-contracts/src/services/mod.rs` | 导出具体 StorageService | `specs/storage-resources/spec.md::Requirement: 类型化服务和范围` | 1 |
| `../CodeAgentContracts/crates/storage-contracts/src/services/storage.rs` | 具体 Service，委托后端 | `specs/storage-resources/spec.md::Requirement: 类型化服务和范围` | 1 |
| `crates/core/plugins/infrastructure/storage/Cargo.toml` | 唯一实现 crate 和元数据 | `specs/storage-resources/spec.md::Requirement: 类型化服务和范围` | 1 |
| `crates/core/plugins/infrastructure/storage/src/lib.rs` | 根导出 | `specs/storage-resources/spec.md::Requirement: 类型化服务和范围` | 1 |
| `crates/core/plugins/infrastructure/storage/src/config.rs` | 技术配置/限额 | `specs/storage-resources/spec.md::Requirement: 有界接纳` | 1 |
| `crates/core/plugins/infrastructure/storage/src/descriptor.rs` | 引用生成清单中的 storage | `scripts/generate_core_plugin_catalog.py::generate` | 1 |
| `crates/core/plugins/infrastructure/storage/src/plugin.rs` | 当前 Cordis 适配 | `crates/cordis/cordis-rs/src/plugin.rs::Plugin` | 1 |
| `crates/core/plugins/infrastructure/storage/src/plugin/factory.rs` | Factory/Activation | `crates/core/plugins/infrastructure/core-primitives/src/plugin/factory.rs::Factory::activate` | 1 |
| `crates/core/plugins/infrastructure/storage/src/resource/mod.rs` | 登记、接纳与共享状态 | `specs/storage-resources/spec.md::Requirement: 多位置和资源身份` | 1 |
| `crates/core/plugins/infrastructure/storage/src/resource/platform.rs` | 安全平台入口 | `specs/storage-resources/spec.md::Requirement: 跨进程占用` | 1 |
| `crates/core/plugins/infrastructure/storage/src/resource/platform/unix.rs` | Unix 目录绑定与锁 | `specs/storage-resources/spec.md::Requirement: 跨进程占用` | 1 |
| `crates/core/plugins/infrastructure/storage/src/resource/platform/windows.rs` | Windows 句柄、ACL、替换 | `specs/storage-resources/spec.md::Requirement: 跨进程占用` | 1 |
| `crates/core/plugins/infrastructure/storage/src/file.rs` | 覆盖、读取和删除 | `specs/storage-file/spec.md::Requirement: 完整覆盖和失败结果` | 1 |
| `crates/core/plugins/infrastructure/storage/src/jsonl/mod.rs` | JSONL 操作入口 | `specs/storage-jsonl/spec.md::Requirement: 持久追加` | 1 |
| `crates/core/plugins/infrastructure/storage/src/jsonl/writer.rs` | 有界合批队列与回执 | `specs/storage-jsonl/spec.md::Requirement: 合批与屏障` | 1 |
| `crates/core/plugins/infrastructure/storage/src/jsonl/reader.rs` | 行边界读取 | `specs/storage-jsonl/spec.md::Requirement: 只读和尾部恢复` | 1 |
| `crates/core/plugins/infrastructure/storage/src/jsonl/recovery.rs` | 自动及显式独占尾部修复 | `specs/storage-jsonl/spec.md::Requirement: 只读和尾部恢复` | 1 |
| `crates/core/plugins/infrastructure/storage/src/db/mod.rs` | 借用与命令入口 | `specs/storage-database/spec.md::Requirement: 受管理数据库借用` | 1 |
| `crates/core/plugins/infrastructure/storage/src/db/executor.rs` | 专属连接执行器 | `specs/storage-database/spec.md::Requirement: 原子更新` | 1 |
| `crates/core/plugins/infrastructure/storage/src/db/query.rs` | 参数、标识符和结果 | `specs/storage-database/spec.md::Requirement: 值和查询` | 1 |
| `crates/core/plugins/infrastructure/storage/src/db/transaction.rs` | 结构初始化/完整读改写/组合事务/回滚 | `specs/storage-database/spec.md::Requirement: 结构声明和初始化`、`specs/storage-database/spec.md::Requirement: 组合操作事务` | 1 |
| `crates/core/plugins/infrastructure/storage/tests/plugin.rs` | 真实生命周期集成 | `specs/storage-resources/spec.md::Requirement: 停用和取消` | 1 |
| `crates/core/plugins/infrastructure/storage/tests/contract.rs` | 三介质和归属集成 | `specs/storage-resources/spec.md::Requirement: 类型化服务和范围` | 1 |
| `crates/core/plugins/infrastructure/storage/tests/resources.rs` | 资源和边界集成 | `specs/storage-resources/spec.md::Requirement: 多位置和资源身份` | 1 |
| `crates/core/plugins/infrastructure/storage/tests/file.rs` | File 公共行为 | `specs/storage-file/spec.md::Requirement: 完整覆盖和失败结果` | 1 |
| `crates/core/plugins/infrastructure/storage/tests/jsonl.rs` | JSONL 公共行为 | `specs/storage-jsonl/spec.md::Requirement: 持久追加` | 1 |
| `crates/core/plugins/infrastructure/storage/tests/db.rs` | DB 公共行为 | `specs/storage-database/spec.md::Requirement: 原子更新` | 1 |
| `crates/core/plugins/infrastructure/storage/tests/storage_process.rs` | 独立子进程异常退出/占用 | `specs/storage-jsonl/spec.md::Requirement: 持久追加` | 1 |
| `crates/core/plugins/infrastructure/storage/tests/support/mod.rs` | 公共 API 装配和清理辅助 | `specs/storage-resources/spec.md::Requirement: 停用和取消` | 1 |
| `crates/core/plugins/infrastructure/storage/tests/support/io_faults.rs` | 仅测试使用的持久化阶段故障夹具 | `specs/storage-file/spec.md::Requirement: 完整覆盖和失败结果` | 1 |
| `crates/core/plugins/infrastructure/storage/tests/unit/resource/limits.rs` | 私有预算边界 | `specs/storage-resources/spec.md::Requirement: 有界接纳` | 1 |
| `crates/core/plugins/infrastructure/storage/tests/unit/file/stages.rs` | 文件发布阶段内部故障验证 | `specs/storage-file/spec.md::Requirement: 完整覆盖和失败结果` | 1 |
| `crates/core/plugins/infrastructure/storage/tests/unit/jsonl/stages.rs` | 追加回执和同步阶段内部故障验证 | `specs/storage-jsonl/spec.md::Requirement: 合批与屏障` | 1 |
| `crates/core/plugins/infrastructure/storage/tests/unit/db/stages.rs` | 事务最终结果内部故障验证 | `specs/storage-database/spec.md::Requirement: 未知结果和连接所有权` | 1 |
| `docs/engineering-quality.md` | 新增存储测试导读 | `specs/storage-resources/spec.md::Requirement: 停用和取消` | 1 |
| `scripts/cordis_api_audit/api_reference_content.py` | 受影响模块行为说明/归属 | `AGENTS.md::Rust Cordis API 文档` | 1 |
| `docs/rust-cordis-api/index.html` | 通过既有脚本生成 | `scripts/cordis_api_audit/build_api_reference.py` | 1 |

### D1-1. Service、契约及接口形态

`StorageService` 实现 `Service::NAME = "codeagent.storage"`，并分别持有 `Arc<dyn DatabaseOpener>`、`Arc<dyn JsonlBackend>`、`Arc<dyn FileBackend>`。三种接口按操作类别独立定义。`DatabaseOpener` 按路径建立数据库借用，`DatabaseBackend` 提供单个 `DatabaseHandle` 上的操作。后端方法返回 `StorageFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, StorageError>> + Send + 'a>>`，实现用 `Box::pin`。业务通过统一 Service 调用，各实现可独立实现和替换。

StorageService 提供 `open_database(path)`、`save_file(path,data)`、`read_file(path,offset,limit)`、`delete_file`、`file_exists`、`append_jsonl`、`read_jsonl`、`flush_jsonl`、`close_jsonl`、`repair_jsonl_tail`。值/路径取得独立所有权。DatabaseHandle 委托 db_ensure_schema/insert/query/count/update/update_atomic/delete/transaction/close；精确字段从 S 的 Service、数据类型及数据库接口段继承，不另行创造业务字段。组合事务是结构化操作序列，首版不提供任意 SQL 文本、表达式或语句批次入口。

DatabaseHandle 是同一逻辑借用的 Arc，clone 不增加独立借用；显式 close 让同借用全部克隆失效，不影响另一次 open 得到的借用。最终 Drop 把释放消息交给已跟踪的执行器，不 spawn 脱离生命周期的任务。

首版由插件装配三个后端。装配创建一个 `Arc<ResourceRegistry>` 和一个代次接纳门禁，再将同一组资源协调对象与各介质配置传给各自构造函数。`StorageRuntime::service` 将三个独立实现传给 `StorageService::new`。业务继续按具体 Service 类型取用。选定的实现须满足其介质契约与受管理资源协议。替换发生在发布前，同一代次保持固定装配。

三个后端依赖公共契约和可复用的资源管理组件。DB 持有连接、借用和命令队列，JSONL 持有写入器、队列、回执和修复状态，File 持有操作中的句柄和替换流程。资源登记按介质管理，统一的代次和预算用于接纳及排空。以后拆出后端时沿用各自的资源协议和生命周期。

### D1-2. 路径和资源登记状态机

路径由上层指定；首版接受本机磁盘的完整本地路径；已识别的 NAS/SMB/NFS 位置、相对路径、未展开 `~`、设备路径和不支持类型在目标写入前拒绝。拒绝输入不会创建目录或目标。平台和 SQLite 目录使用前提见 Q2。

建议 `ResourceKey = 绑定父目录身份 + 原子文件名`，辅以打开后文件身份复验；Windows 用卷/文件 ID 与句柄打开规范，Unix 用目录 fd 与设备/inode。不得统一 lower-case 模拟平台大小写，已有多硬链接写入拒绝。

登记项状态为 Opening → Open → Closing → Closed，执行故障进入 Faulted；正常关闭彻底结束后才可从新打开重新建立协调器。Opening 预留必须在异步打开前登记；打开失败移除预留并释放预算，已经打开的故障不得直接移除以逃避隔离。

登记锁中只做查找、预留和状态切换，离开后进行 IO。同一种介质对同一物理目标的访问共享资源状态。业务为每个数据路径选择唯一介质，SQLite 管理自己的辅助文件。

JSONL 的跨进程写入占用按已确认的 Q2b 处理：另一进程占用时先等待，在有限等待期限内取得写入权后才核验尾部并接纳追加；到期仍未取得占用则返回 ResourceBusy，此请求不写入目标、不让写入器进入 Faulted。取得占用前可取消；等待不持有资源登记锁，不阻塞 Tokio 工作线程。等待时限使用独立技术配置 `jsonl_lock_timeout_ms`，已确认默认 5000 毫秒；不借用 JSONL 合批间隔或 SQLite busy timeout。以单调时钟记录本次占用等待的统一截止时间，重试获取锁不重置期限；取得占用前取消不写入目标。该时限不限制取得占用后的文件写入和同步耗时。配置只接受正整数，零值与溢出拒绝；首版不提供无限等待。锁释放后的多个竞争进程不承诺跨进程全局 FIFO。

读操作绑定完整版本的句柄，替换时不拼接版本。创建父目录与访问控制只作用于新建的受管理目录，保留已存在权限。目录切换竞态须通过 Q2 的平台方案验证，不能仅先 canonicalize 再按字符串重开。

### D1-3. 接纳、有界预算和取消

一次接纳在同一短临界区中校验 generation/借用状态、请求大小和资源预算；只有全部通过才预留队列槽/字节与 DetachedWritePermit，然后转交 worker。任何一步失败退还本次所有预留，返回 Closed/ResourceLimit/ResourceBusy 之一且不产生目标写入。

每资源命令队列 FIFO；SQLite 专属 OS worker thread 持有 Connection 并 blocking_recv，其他文件任务用有界 spawn_blocking；worker 拥有 permit 和命令参数。调用方 future 被 drop 只丢失接收端，不能取消已接纳事务或写入。回执发送失败后仍释放完成资源，绝不自动重试。

技术默认限额采用 S:471-494，包含默认 5000 ms 的 JSONL 占用等待。测试缩小配额检查 0、上限减一、上限、上限加一；checked arithmetic 拒绝计数溢出。查询总字节预算在构造结果时逐值累计，不能先收集无限数据再拒绝。

### D1-4. DB 的连接和查询执行

每物理数据库共享一个连接 worker；执行器只接受本代次有效借用命令。open 复用 worker，但产生独立借用 ID。最后一次借用 close 先标 Closing、等待已接纳操作再关闭连接；open 遇到 Closing 等待结束或返回 ResourceBusy，不创建第二 writer。

打开并验证 foreign_keys、journal_mode、synchronous 和 busy timeout；建议沿用 0.32 bundled rusqlite，journal 四值 Wal/Delete/Truncate/Persist，禁用 off/memory。不自动添加业务表或版本标记。SQLite 配置未成功全部应用前不发布借用。

DbSchema 声明表、字段的 Integer/Real/Text/Blob 类型、可空性、显式非空主键及普通/唯一索引；没有 SQL 表达式或迁移脚本字段。标识符作为单一名称按 SQLite 规则引用，按实际大小写规则检查重名，值用占位参数。DbValue 明确 Null/i64/有限 f64/Text/Blob；Null 等值生成 IS NULL，不把 Blob 自动 JSON 化。类型与字段校验使用已声明结构，不依赖 SQLite 宽松转换；缺少必填列、重复过滤列、未知列及非法类型拒绝。

db_ensure_schema 在同一 worker 的单事务内核对已存在结构并实际创建缺少的表和声明索引，重复匹配声明不改数据，失败回滚本次全部结构变更。拒绝空/重复声明、无主键、可空主键、不存在的索引列和空索引。技术预算 max_schema_items 逐项 checked 累加表、字段、主键列引用、索引及其列引用；声明字节受已有请求/队列预算限制。Q3a 已确认已有表与声明不兼容返回 Conflict 并保留结构与数据，不加入业务版本或升级流程；逐项结构比对细则仍作为实现草案随整套设计审阅。Q5a 已确认同库组合操作事务，具体执行见 D1-5；这与开放任意 SQL、内置业务升级是不同能力。

db_query 的 eq 为 AND；空条件全表；按指定列排序后以主键升序打破同值，无排序则主键升序。offset 默认 0，limit 默认 max_query_rows，0 返回空；显式超上限拒绝。正常分页只返回该页，字节超预算报 ResourceLimit，不先无限收集。db_count 用相同 eq 统计全部匹配数（空条件全表），checked 转 u64；count/update/delete 拒绝非空排序和分页字段，不能静默忽略。所有内部 SQL 由这些结构生成，无通用 SQL 后门。

### D1-5. 原子更新和未知结果

校验完整显式主键、非 NULL、无排序/分页；取得 SQLite BEGIN IMMEDIATE 后读取事务内当前行。无记录返回 RecordNotFound 并结束事务。只把本次独立 DbRecord 交给同步 FnOnce 回调；回调不能 IO、await 或重入 Service。

回调输出是非主键字段更新集；空集合返回当前行；未知列/主键修改/类型不支持返回 InvalidUpdate。write、读取更新后完整行、commit 全部在同 worker 命令完成；其他写命令不能插入。回调最多执行一次；捕获其 panic 后 rollback，不能将发生 panic 的闭包重放。

事务执行错误先尝试回滚并核实 autocommit；只有明确未提交且回滚成功才返回普通错误。commit 报错或 rollback 结果不确定时保存首次 UnknownState、隔离所有借用，后续命令拒绝 ResourceFaulted；close 仍可运行以释放资源。健康重开前由调用方核对已保存状态，不自动重复原请求。

同库组合操作事务按 S 的“组合操作事务”段展开：`DbWriteOperation` 采用 Insert/Update/Delete 三种受控动作，`db_transaction` 返回提交后的逐项影响行数；类型与方法为本项目的公共接口草案。worker 整组一次接纳，在单个 BEGIN IMMEDIATE 中执行，使用内部不排队、不自行提交的操作函数，不能调用公开 CRUD 造成重入或嵌套提交。连接始终归 worker，其他同库命令等到整组结束。未匹配更新/删除为0，不隐含业务断言；错误回滚成功后返回原错误类别及零基 operation_index，BEGIN/COMMIT/ROLLBACK 自身故障无操作下标，以 stage 区分。COMMIT 前不回传部分结果。

空操作组 InvalidQuery；超过建议 max_transaction_operations=256 或字节预算 ResourceLimit，超限前完成检查。结构校验沿用对应动作的错误类别，非法 filter/字段不改变目标。预留一个命令槽和覆盖整组字节的预算及在途许可，结果 Vec 提前有界预留；结果预算不足在写入前拒绝。取消和关闭沿用 D1-3/D1-9。普通错误只有回滚成功才可认为未生效；未知提交/回滚按同一隔离规则处理。此草案不接纳 DDL/迁移、嵌套事务、SQL、查询回调或跨 await 句柄；查询驱动的多记录计算以后另行评审，既有单记录完整更新继续有效。

### D1-6. File 覆盖、范围读取和删除

创建目标同目录随机且独占的临时文件，写全 Vec<u8>、sync_all、原子替换、平台发布同步，最后回复成功字节数。替换前失败保留旧目标，删除可确认属于本次的临时文件；替换后发布失败返回带 stage 的 UnknownState，不声称目标未变。

Unix 使用目录 fd 配合 openat/renameat。Windows 绑定目录和目标句柄，使用平台覆盖原语及 FlushFileBuffers。发布和断电边界仍按 Q2 验证。

read_file(offset 字节, limit 字节) 在稳定句柄读取。offset>=EOF 或 limit=0 返回空，不存在为 FileNotFound。file_exists 只将 NotFound 视为 false。delete_file 对 NotFound 幂等成功，对非普通文件报错，删除完成所需同步后才返回成功。

### D1-7. JSONL 写入器、合批与屏障

writer 按路径共享 Arc。接纳前序列化为单条 JSON 加换行并校验单行上限；保留 oneshot 回执及 permit，首条建立截止时间，新请求不推迟截止。batch 到期或收到 Barrier/Close 时 write_all 全批，flush buffering，sync 文件，新文件完成目录发布后才回复所有 Append 成功。

Barrier 进入同一 FIFO 并强制推动前序待写 Append；接纳时捕获尚未完成的前序顺序范围，只等待其完成，不等待后来请求。已完成成功的前序自然满足屏障；范围内失败即使回滚完成也使该屏障失败，不能将“文件已恢复”当作“追加持久化成功”。已完成报错的历史请求不污染后续独立屏障。完成/失败摘要仅保留到覆盖屏障收束，受队列预算约束。没有 writer 且不存在已登记故障时空屏障可成功；未知结果故障不可移除登记后绕过。

批次开始前在跨进程独占下核对身份、完整前缀并记录before_bytes；write_all/sync失败进入RollingBack，保留全部占用/许可并等待同进程读取有稳定视图。使用无用户态写缓冲的IO（若有缓冲须先丢弃失败内容），对同一文件truncate到before_bytes、sync并复验身份/长度。确认恢复后原Io错误附outcome=RolledBack，本批全部失败但不永久Faulted，后续独立请求可继续；绝不自动重放失败批次。恢复任一步失败或新文件发布无法确认，返回UnknownState并保留原始/回滚原因，写入器Faulted，后续append/read/barrier拒绝；close仍释放。新文件只有空前缀和命名空间发布均可证明才允许恢复后继续，进程中途退出留下的残尾仍按启动核验处理。精确动作遵循S的“追加失败的受控回滚”段。

普通读取扫描合法完整行边界，残缺尾行返回RecoveryRequired且不改文件。合法追加已接纳且取得独占后调用scan_and_repair_tail；验证全部完整前缀后，只有未换行尾段可截去并同步，之后才记before_bytes和执行新批次。非法/超限追加在修复前拒绝，中间损坏或核验超限不截断。受控读取与writer协调到完整行边界，成功追加后的新读取包含该行。read offset是行数，limit是条数，同时执行字节预算。

### D1-8. JSONL 自动/显式恢复与关闭

自动和显式恢复共用scan_and_repair_tail。显式repair要求独占模式且没有在途写入；自动恢复在追加writer独占期、首次新写入前执行，不获取第二把锁或调用排队的公开repair。按块流式验证全部前缀，带换行的非法JSON返回Json且字节不变；最后未换行的一段仅可整体移除，即使它单独语法完整。空文件/全部合法完整行不截断，removed_bytes=0；核验单行或资源预算超限在截断前拒绝。

先记录original_bytes并验证完整前缀，再truncate到retained_bytes、sync及复验身份/长度；显式调用返回三字段报告，自动恢复只作内部诊断，不提前回执新追加。截断/同步无法确认返回UnknownState并隔离；修复成功而新追加失败时Q5b只回到已修复前缀。正常read不触发repair。显式repair与活动writer冲突返回ResourceBusy/Conflict，不偷偷关闭其他调用者；自动路径沿用已确认5秒占用等待，持锁期间完成核验/修复/追加不留交接空窗。

close 标 Closing，停止新接纳，推动剩余batch，等待真实IO及必要回滚/回执结束，传播关闭接纳时仍在途追加的失败和首次不可恢复故障，然后关闭句柄/释放占用。已完成且明确报错的成功回滚不永久污染以后独立close；清理错误仍汇总。close完成前reopen不并行创建第二writer；故障项清理与状态核对不得借移除登记绕过。

### D1-9. Cordis 代次与工厂

以实际 C1/C2/C3 为准，prepare 校验配置。apply 创建 Runtime，统一装配三个介质，先以 `ctx.defer("storage.close", ...)` 注册 drain，再以 `ctx.provide(Arc::new(runtime.service()))` 发布。provide 失败传播 ResourceError，已登记清理仍有效。ctx.plugin 挂载，Activation 消费自己执行 dispose。

取消信号与接纳计数共同防止新操作越过退役。cleanup 统一关闭接纳和新资源打开，通知三个后端各自排空并关闭句柄，等待在途许可归还，最后释放共享协调资源。所有介质都完成收束后汇总错误。已接纳命令仍以实际提交或回滚结果应答。未来拆分时，单个后端的退役先关闭该后端接纳并排空自身资源，共享协调器在最后一个依赖它的后端退役后释放。首版整插件退役通过上述装配统一触发。

一次关闭并发调用共享完成状态。旧 Service/DB 借用在退役后永远 Closed；新挂载使用新 Runtime，不重新打开旧 gate。保留一个独立进程测试验证 dispose 不早于实际阻塞 IO 完成。

### D1-10. 测试可控性与诊断

测试通过真实 Context 获取 Service；测试资源和生成文件置于 tempfile 的任务独占目录，测试完 drop/close 后删除。仅跨进程测试故意保留到父进程核验结束，随后清理。

私有阶段注入的 UT 入口位于 tests/unit/，由源模块用 cfg(test)/path 引入，并配合 tests/support/io_faults.rs。集成测试链接的生产 lib 不带 cfg(test)，不能声称它能访问这些私有 hook。表中 F02/F03/J02/J03/J04/D08 采用同一场景的双层验证：UT 精确注入阶段、公开 Service 的 SDV 用子进程及可控测试文件系统的同步/写入失败验证结果。外部测试环境的安装、支持平台及真实故障触发方式在 Q2 中确认；缺乏故障环境时明确记作未执行，不能用自写的模拟 StorageBackend 报告真实本地后端通过。

不得为测试公开可篡改的连接或全局故障开关。已建测试二进制可用 current_exe 子进程执行受控 worker 用例，父进程只在收到明确 IPC 成功/阶段信号后 kill，不用 sleep 猜已写入。

日志不输出内容或参数，指标不以完整路径为高基数标签。记录 operation、medium、generation、stage、queued_bytes 和 failure class；UnknownState 与未接纳错误分开。

## Risks / Trade-offs

- [当前清单固定 28 L2] → 已确认独立新增 storage；实施时同步 SSOT、生成清单及 29 个唯一逻辑身份的精确回归，保留 7 reserved，不能只放宽检查。
- [平台目录绑定、租约和替换的细节须逐一验证] → Q2 定具体机制并用真实跨进程/目录替换测试，不承诺任意外部程序都受锁控制。
- [结构声明可能被误作自动迁移] → Q3/Q3a 已限定首版无任意 SQL 与业务升级流程；内部初始化与 CRUD 使用同一 worker。Q5 单独对齐组合操作事务等基础执行机制，不把业务升级塞进基础层。
- [100ms 合批增加单次时延] → 它是上限建议值，屏障提前推动；保留同步成功条件，评审时可调时延。
- [SQLite 单连接降低读吞吐] → 首版优先可验证顺序；测量后再引入只读池，不能将 WAL 等同于并发读实现。
- [技术默认值需适应真实负载] → 容量上限和合批时间可配置，通过边界测试验证。

## Migration Plan

1. Q1 独立登记、Q2a–d 平台及占用策略、Q3 DB 能力、Q3a 无业务升级流程已确认；跨进程策略沿用本设计核对的 DSH 对应执行机制。
2. 一致性复核通过后实施登记和契约，按 tasks 顺序实现共享资源、File、JSONL、DB 与 Cordis 组合。
3. 保持现有服务不消费新存储 Service；只通过测试消费者验收，新库路径与原主库分离。
4. 完成目标包和 workspace 门禁；再由后续业务接入变更决定替换路径，不能在本变更打开原主库的新写入口。
5. 回滚本变更的装配不删除任何调用方数据或未核实临时文件；未接入业务前不需要迁移现有数据库。

## Confirmed Review Decisions

### Q1. 独立登记 StoragePlugin（2026-12-01 已确认）

用户选择“独立登记 StoragePlugin”。实现目录为 `crates/core/plugins/infrastructure/storage/`，逻辑身份 `storage`，包名 `codeagent-plugin-storage`；一个实现 crate 包含 DB、JSONL、File，独立工厂和停用句柄。本次不登记上层业务 Store。

实施时将 29 个逻辑身份增加为 30 个、22 个 MVP 增加为 23 个，保留 7 个 reserved。同步根清单、生成描述符、目录文档和检查回归。

### Q2a. 首版支持三个平台（2026-12-01 已确认）

用户选择 Windows、Linux、macOS。三个平台均纳入设计和验收范围；不能用一端编译通过代替另一端真实运行。尚未实际运行的项明确标记为未执行，不报告为平台验证通过。平台及进程验收按本文件末节执行。

### G1. 设计一致性复核与开发启动（2026-12-01 已确认）

用户逐项审阅设计后，授权在一致性复核通过后启动开发，包含测试代码、生产登记和依赖变更。

### Q2b. JSONL 跨进程占用等待后超时（2026-12-01 已确认）

用户选择“等待第一个进程释放，超时再返回占用错误”。第二进程取得占用后才能追加；期限内释放则可继续，期限到达仍占用则返回 ResourceBusy，未取得写入权的请求不产生目标写入。保留第一进程已确认的记录。默认等待时限见已确认的 Q2c。

### Q2c. JSONL 占用等待默认 5 秒（2026-12-01 已确认）

用户选择“5 秒”。技术配置 `jsonl_lock_timeout_ms` 默认 5000，调用方可在插件配置中调整正整数时限。只计算取得跨进程写入权的等待；期限内释放则继续，期限到达仍占用则返回 ResourceBusy 且该请求不写入。JSONL 合批、磁盘同步与 SQLite 锁等待各有独立语义，不能共享或混淆截止时间。

### Q2d. 首版本机磁盘，网络共享盘后续扩展（2026-12-01 已确认）

用户选择“首版支持本机磁盘，网络共享盘后续扩展”。Windows、Linux、macOS 的本机用户目录和多个项目目录均在范围内；NAS、SMB、NFS 等网络文件系统不列入首版支持保证。已识别为网络文件系统的位置在执行目标写入前明确拒绝，错误携带不支持文件系统的诊断原因；不能通过切换 SQLite journal 模式宣称获得网络盘支持。

网络挂载识别须使用平台实际路径/卷/挂载信息，不只看是否含 UNC 字符串；映射盘符及挂到普通目录下的网络盘同样属于网络位置。无法确认兼容性的文件系统不宣称已经验证。真实网络环境缺失时该识别测试如实记为未执行；不把两个进程访问本机目录误判成网络存储。

### Q3. 首版结构化 DB 能力，不开放任意 SQL（2026-12-01 已确认）

已核对 DSH 的 `packages/storage/storage/src/backend.ts::KvUnit`、`storage-domain/src/domain.ts::KvTable` 及 `storage-sqlite/src/unit.ts::SqliteKvUnit`。其通用公开接口是 loadAll、按 key 保存/删除/批量删除、global 和关闭，domain 另提供 get/entries/size/update；不向消费方公开任意 SQL 执行、任意 SQL 查询或任意跨表事务接口。SQLite 后端内部使用 SQL，不能据此声称业务接口支持 SQL。

DSH 的 session-query-sqlite 提供会话检索服务，属于独立业务查询实现；它不通过通用 storage 向业务开放原生 SQL。当前 CodeAgent 上层参考明确的需求包括索引增删改查、按 session_id/type 等值筛选、排序分页和条目计数；已有建表声明不等于需要任意运行期 SQL。现有 Rust 会话主库确有复杂 SQL，但本次不替换其链路，不能据此直接扩张新插件范围。

用户选择“采用，先覆盖这些明确需求”：表结构声明、记录增删改查、筛选分页、计数和完整更新。系统设计、接口、D02/D04/D10 和任务已统一删除任意 SQL/批量 SQL 公开面；SQL 仅为底层实现机制。作出该决定时的参考解释仅覆盖通用 KV，尚不完整；已重新核对新会话 SQLite 并在 Q5 列明基础执行问题。Q5a 的受控事务接收结构化操作组。

### Q3a. 首版无业务版本与升级流程（2026-12-01 已确认）

用户选择“按这个边界设计首版”：基础层提供建表、受控读写和并发事务保证，不加入业务版本管理或升级流程；已有表与声明不兼容时先报错并保留原表和数据。业务层负责为何升级、旧值如何转换、升级时机；业务升级及所需基础执行接口以后单独设计。基础层不向业务出借连接，也不能把多次独立 CRUD 当成一次原子升级。

DSH 会话 SQLite 具有自己拥有的业务升级链，和通用 KV 的兼容版本不是同一机制；详见 reference-audit.md 的 E2/E10。此前基于遗漏会话 SQLite 提出的物理模型二选一已撤回，不记为用户决策。

### Q5a. 基础层提供组合操作事务（2026-12-01 已确认）

用户选择“要，基础层提供这种保证”：一次提交多条数据库操作，全部成功才生效，任一步失败且回滚成功时全部撤销。业务定义动作及组合，基础层提供受控执行与事务机制。DSH 新版私有 `SqliteStore::transaction` 是机制参考，不声称它已有相同公共接口。`DbWriteOperation` / `db_transaction` 等接口声明由本项目定义。若提交或回滚结果未知，仍必须明确报告 UnknownState，不能虚称全部撤销。

### Q5b. JSONL 失败先尝试恢复原长度（2026-12-01 已确认）

用户选择“采用这种恢复处理”：写入或同步失败时在独占控制下尝试恢复到追加前长度并同步；确认恢复成功后本次报失败、后续独立操作可继续，无法确认恢复则隔离并报错。失败内容不自动重试，成功回执仍在完整持久化后；对应DSH appendLines/rollbackAppend机制。屏障、close、合批和新文件发布的执行细节按 JSONL 规格中的执行顺序验收。历史残尾自动处理另见已确认Q5c，不扩大成自动清理任何损坏。

### Q5c. 新追加前自动处理未完成尾行（2026-12-01 已确认）

用户选择“追加前自动处理未完成尾行”：参考DSH在新追加前持有独占、完成可恢复物理尾部处理的机制；本插件的普通JSONL仅移除最后未以换行完成的尾段，保留全部完整合法行，同步后再追加。中间损坏报错，普通读取不改文件，显式修复接口继续保留。非法追加不应触发修复，恢复未知仍隔离；本项不批准压缩日志、会话格式转换或自动删除完整坏行。

## 实施验收事项

此处记录实现阶段的验证事项及首版技术默认值。真实磁盘、跨进程和故障行为以验收测试结果为准。

| 编号 | 验证事项 | 实施依据 | 影响任务 |
|---|---|---|---|
| Q2 | 三平台的锁、目录绑定及持久发布 | 已确认本机磁盘、Windows/Linux/macOS 和 JSONL 等待 5 秒。按下文的平台原语实现，验证数据库目录使用前提及 Windows 目录项发布 | 1.5–1.15 |
| Q5 | 继续以 DSH 新版源码对齐基础执行机制 | A1/A2 的数据库事务和 JSONL 恢复已确认。同目标占用按介质应用 DSH 对应机制，平台目录绑定和替换按下文验收。 | 1.4–1.13 |
| Q4 | 技术默认容量、100ms 合批和大文件接口 | 采用 S 的可配置技术默认值，包括 64 MiB 全量写上限和有界读取。 | 1.4–1.13 |

## 模块解耦与业务覆盖复核

后端装配已纳入 D1-1 和 D1-9。R14 验证通过原 Service 独立替换三个角色。真实后端分别验收同介质的跨进程写入。首版后端在一个插件内装配，独立接口为后续拆分留出边界。替代实现须兑现该介质契约。

覆盖核对以 [四个业务 Store 原稿](../../../../CodeAgentDesign/system_spec/内核/基础设施/系统设计-内核-基础设施-存储模块-业务层参考.md) 和现有 Core 源码为依据。下表覆盖的是已看到的用例，其中有些要求属于后续迁移或业务组合。

| 场景 | 草稿可表达的行为 | 待核对或补齐 |
|---|---|---|
| 用户级和项目级配置 | 上层传绝对路径，按文件读写、完整覆盖、判断存在及删除 | 单文件覆盖适用业务原稿。现有 Cordis 配置文档还会锁住多个源文件、检查编辑冲突和处理失败回滚，需要保留其原语义。依据 `crates/cordis/cordis-rs/src/loader/config_document.rs:459-520` |
| 图片和文件索引 | 业务原稿默认图片上限 4 MiB，落在草稿单次写 64 MiB、读 8 MiB 范围内。索引的等值筛选、创建时间排序、分页和删除可表达 | 当前 Core 附件制品实际用 `NOREPLACE` 发布，现有 `save_file` 是覆盖写，配合 `file_exists` 仍有竞态。如果要复用底层，需先有原子的“目标不存在才发布”。文件与索引的并发去重、失败补偿和引用删除归业务。依据 `crates/core/plugins/context-management/session-management/src/storage/attachment_gc/unix_files/artifacts.rs:50-98` |
| 超大文本 | 预算内可写完整文件、按字节分段读取并维护索引 | 4,000 token 是原稿的落盘触发阈值，未给出可保存的最大字节数。超过建议 64 MiB 的内容当前无法保存。原稿用字符偏移，File 用字节偏移，业务须用 UTF-8 扫描或索引处理，不能直接传字符偏移。若要求连续分段读取同一文件版本，需使用不可变内容路径，或另评估稳定读句柄 |
| 业务参考的 JSONL 日志与 SQLite 索引 | JSONL 可持久追加、分段读取和关闭。同库 `messages`、`parts` 索引可组合提交，并按会话筛选、排序、分页和计数 | 业务必须决定如何串行分配 revision，如何识别 JSONL 已落盘但索引未更新，以及如何重建、去重与避免删除后复现。单条 JSONL 记录和查询结果的容量须与业务负载核对。基础设施保障各介质操作完整性，双写最终一致由业务实现 |
| 已运行的 Core 会话主库 | 可复用新草案中的部分事务原则 | 现有追加需同一事务内检查会话状态、读取事件高水位、计算下一序号、插入事件并发布通知。草案的固定增删改序列无法执行事务内查询与据其结果写入。另有游标范围查询、外键、FTS、迁移和备份恢复。当前首期独立验证，后续接入需独立评审。依据 `crates/core/plugins/context-management/session-management/src/storage/events.rs:218-259`、`migrations/004_events_snapshots_checkpoints.sql:1-5`、`migrations/007_memory_fts.sql:1-2` |

本轮供审阅的变更为三个独立后端的装配边界。原子无覆盖发布、超大文本与 JSONL 的输入上限，以及首批业务接入范围仍按上表核对。已运行主库的接入范围按单独的接入设计复核。

## 跨进程占用与三平台实现

### 由谁占用、何时释放

业务给每个数据文件分配一种存储介质。按 DSH 对应实现采用 SQLite 原生事务锁、JSONL 单写者租约和普通文件原子替换。

| 操作 | 如何取得占用 | 何时释放 |
|---|---|---|
| DB 打开 | 两个 Server 可以按 SQLite 规则打开同一库。SQLite 持有事务锁，并管理主文件及 `-wal`、`-shm`、`-journal` 辅助文件。 | SQLite 在事务结束时释放事务锁，连接关闭时释放其余连接资源。 |
| JSONL 写入器 | 按 DSH 方式持有单写者租约。竞争者按已确认的配置和统一截止点等待，默认 5 秒。持租约期间完成写入、截断回滚和尾部修复。 | 写入器排空并关闭文件句柄后释放，进程异常退出由操作系统释放。 |
| File 覆盖或删除 | 同目录临时文件完整替换。多进程均成功时最后完成替换的版本生效，删除与替换的结果由各自目录项操作的顺序决定。 | 同进程队列在发布及同步收束后处理下一项。 |
| JSONL 读取 | 同进程通过本地协调等写入或回滚结束。跨进程读取比较前后身份、长度和可用变化信息，受读取预算限制。观察到变化重读一次，仍变化报 ResourceBusy。只返回完整合法行。 | 一次读取持有一个绑定的文件句柄。 |

JSONL 跨进程只使用写入器租约。另一进程的读取可能观察到完整但尚未收到写入成功回执的行。持久化以追加成功回执为准。

JSONL 写入器采用 DSH POSIX 的稳定锁文件方式。锁文件留在目标父目录，使用不截断方式打开，核验目录项与句柄文件身份一致。Windows 优先复用 Core 已有的 `std::fs::File::try_lock` 实现同一租约生命周期，避免 DSH 的 `Local` 命名对象受 Windows 登录会话范围限制。合法路径别名须归并到同一锁，锁文件名予以保留。

### 平台路径与落盘

| 平台 | 原语 | 验收边界 |
|---|---|---|
| Linux | JSONL 对稳定锁文件使用 `flock`。普通文件使用目录 fd、`openat`、`renameat`、`unlinkat`。临时文件同步后替换并同步目录。 | 核对实际挂载类型，测试旁路目标未修改。 |
| macOS | JSONL 沿用 `flock`。普通文件沿用目录 fd 和同目录替换，路径等价按本机文件系统规则处理。 | 覆盖 APFS 大小写配置、目录同步及异常退出后的数据可见性。 |
| Windows | JSONL 通过 Rust 文件锁持有稳定锁文件。普通文件绑定父目录句柄并按卷号和文件 ID 核验，临时文件同步后执行同目录覆盖。 | 验证 NTFS 占用、原子替换、目录项发布及删除错误阶段。进程退出与机器断电分别报告。 |

平台在创建目标或锁文件前按实际卷和挂载类型识别本地位置。目录绑定和替换参考 Core 已有平台原语。

### SQLite 路径保证和验证

标准 rusqlite/SQLite 按路径打开主文件及辅助文件。`SQLITE_OPEN_NOFOLLOW` 与打开后身份复验可以减少风险，但 Unix 下仍有一个间隙：外部程序可能在 SQLite 使用路径前改名或替换祖先目录。用目录 fd 对普通文件执行 `openat/renameat` 的保证无法直接传给标准 SQLite。首版使用由运行方控制且打开期间保持原位的数据库目录，核验文件类型、目录身份和辅助文件，将外部目录改名的限制写入使用契约。若要求 SQLite 在外部任意改名下仍能证明旁路无写入，需要单独设计将主文件和所有辅助文件绑定到目录身份的打开机制。现有 R11 无旁路写入断言，适用于采用绑定目录原语的操作。SQLite 的目录使用前提由公开契约明确。

验收用两个真实进程及 IPC，覆盖 JSONL 获取租约、超时、异常退出释放、读取时观察到文件变化，以及 SQLite 两进程事务提交。普通文件并发替换验证任何成功读取都是一个完整版本。平台故障注入方式仍按 Q2 落实。

## Test Design

### 测试策略

- sdv：crate 的 tests/*.rs，通过真实 StorageService/DatabaseHandle 构造输入并读取结果；必须覆盖已确认的 Windows、Linux、macOS，逐平台记录实际执行证据。
- ut（内部）：tests/unit/ 按源路径组织，通过源模块 cfg/path 访问私有预算或故障 hook。只有内部不可观察顺序可单独依赖 ut；公共场景仍有 sdv 结果验证。
- 跨进程：tests/storage_process.rs 的父/子进程用显式 IPC 同步，核验成功回执后 kill writer/reopen 和真实占用。
- 测试实现先锁定下表字面量预期，再写 RED/GREEN。记录证据只在 tmp/、target/、CI；未执行的测试不报告通过。

### Spec → Test 映射

表中 R/F/J/D 编号与 specs 场景一一对应；RF 编号来自 Review Focus。Type=sdv 均需由公开 API 验证。依据行区间以当前系统设计为准。

| 行为 | 前置 | Test Function | Type | 期望值与依据 |
|---|---|---|---|---|
| R01 三能力入口 | 真实 Context 挂载新插件、三个不同临时路径 | `sdv_service_three_media` | sdv | 三类操作均可调用，无业务表自动出现；`D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/基础设施/系统设计-内核-基础设施-存储模块.md:5-29` |
| R14 独立装配 | 经同一个 StorageService 构造入口依次换入仅实现本角色契约的 DB、JSONL 或 File 后端，每轮另外两者用原实现 | `sdv_storage_backends_are_independent` | sdv | 被替换角色的操作仅由选定实现处理，另外两种继续保存并读出本轮数据。实际进程间相同目标的并发由各介质自己的场景验证。`D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/基础设施/系统设计-内核-基础设施-存储模块.md:176-182` |
| R02 用户/多项目位置 | 三个独立绝对路径，各写不同字节 | `sdv_distinct_locations` | sdv | 读取依次为字面量 user/A/B；`D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/基础设施/系统设计-内核-基础设施-存储模块.md:184-197` |
| R03 同资源别名 | 同一合法目标的 . 与 .. 路径表示，同时提交覆盖 | `sdv_aliases_share_coordinator` | sdv | 两次完整串行结果，无混合字节；`D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/基础设施/系统设计-内核-基础设施-存储模块.md:199-209` |
| R04 非法位置 | 相对路径、未展开 ~、非普通目标、指向目标的链接 | `sdv_invalid_path_no_side_effect` | sdv | InvalidPath，目标内容不变；`D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/基础设施/系统设计-内核-基础设施-存储模块.md:184-205` |
| R13 网络位置拒绝 | 平台实际识别的网络共享位置，包含映射盘或普通路径挂载；调用 File/JSONL/DB | `sdv_network_location_unsupported` | sdv | 返回不支持位置的明确错误，写入前目标字节不变；需真实挂载证据，未运行如实标记；`D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/基础设施/系统设计-内核-基础设施-存储模块.md:184-209` |
| R05 配额 | 缩小请求/队列/总字节/打开资源预算并填满 | `sdv_budget_boundaries` | sdv | limit-1/limit 成功，limit+1 ResourceLimit；释放后可再次接纳；`D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/基础设施/系统设计-内核-基础设施-存储模块.md:471-494` |
| R06 旧代次 | 获取旧 Service 和 DB handle，dispose 后重挂 | `sdv_retired_refs_stay_closed` | sdv | 旧引用全部 Closed，新引用可操作；`D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/基础设施/系统设计-内核-基础设施-存储模块.md:461-469` |
| R07 接纳后取消 | worker 持 permit 阻塞，drop 接收 Future 并 dispose | `sdv_cancelled_waiter_drains` | sdv | dispose 在完成信号前未完成，完成后数据可读；`D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/基础设施/系统设计-内核-基础设施-存储模块.md:461-469` |
| R08 等待占用超时 | 子进程持续持有 JSONL writer，父进程请求同一目标超过配置时限 | `sdv_process_writer_ownership` | sdv | 默认配置值为字面量 5000ms；有限时限前不因占用立即报错，到期 ResourceBusy，父进程未追加，原记录保留；`D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/基础设施/系统设计-内核-基础设施-存储模块.md:199-209` |
| R12 等待期间占用释放 | 子进程持有 JSONL writer；父进程已等待，子进程在期限内关闭 | `sdv_process_writer_wait_then_acquire` | sdv | 父进程取得占用后追加成功，两条完整记录依次保留；`D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/基础设施/系统设计-内核-基础设施-存储模块.md:199-209` |
| R09 普通文件跨进程完整替换/RF1 | 两个进程分别写入不同完整字节，并通过 IPC 控制谁先替换，另一调用读取目标 | `sdv_process_file_atomic_replace` | sdv | 每次成功读取只见一个完整版本，最终读到最后完成替换的内容。`D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/基础设施/系统设计-内核-基础设施-存储模块.md:422-434` |
| J12 跨进程读取遇到变化 | 子进程在读取前后两轮检查之间分别追加。阶段同步用可控测试环境。 | `sdv_process_jsonl_read_detects_change` | sdv | 两次检测到变化后返回 ResourceBusy，文件只含写入器产生的内容，写者可继续。`D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/基础设施/系统设计-内核-基础设施-存储模块.md:404-412` |
| R15 两进程写同一 DB | 父子进程同时保有同一库连接，在同一表分别提交两条不同记录 | `sdv_process_database_shared_access` | sdv | 两个进程均能打开和提交事务，各自随后读到两条记录。`D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/基础设施/系统设计-内核-基础设施-存储模块.md:199-221` |
| R16 进程退出释放占用 | 子进程写入并确认一条记录，保持 writer 打开。父进程终止子进程并等待退出，然后打开同一 JSONL | `sdv_process_death_releases_writer` | sdv | 原锁文件留在原位，父进程取得其占用、追加并读到两条已确认记录。`D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/基础设施/系统设计-内核-基础设施-存储模块.md:199-209` |
| R10 挂载失败清理 | 同 Realm 已有 StorageService，候选发布失败 | `sdv_failed_publication_drains` | sdv | 原 Service 有效，候选资源释放；`D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/基础设施/系统设计-内核-基础设施-存储模块.md:443-469` |
| F01 覆盖完整性 | 旧字节 old；两个 writer 写等长全 A/全 B；并发 read | `sdv_file_versions_are_complete` | sdv | 每个读值均为 old/全 A/全 B 中一个；`D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/基础设施/系统设计-内核-基础设施-存储模块.md:422-439` |
| F02 替换前失败 | 已有 old，可控文件系统在临时内容写完前失败 | `sdv_file_prepublication_failure` / `ut_file_write_stage_failure` | sdv + ut（内部） | 返回错误，目标仍为 old，临时文件不遗留；`D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/基础设施/系统设计-内核-基础设施-存储模块.md:422-428` |
| F03 发布后未知/RF2 | 替换为 new 后目录同步失败 | `sdv_file_postpublication_unknown` / `ut_file_sync_after_rename` | sdv + ut（内部） | UnknownState，不返回未写入/不自动重试；`D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/基础设施/系统设计-内核-基础设施-存储模块.md:422-428` |
| F04 有界范围 | 文件字节 abcdef；offset=2,limit=3，再测 EOF/零 limit | `sdv_file_ranges` | sdv | cde、空、空；limit 超上限 ResourceLimit；`D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/基础设施/系统设计-内核-基础设施-存储模块.md:430-439` |
| F05 存在性和删除 | 已有文件、缺失文件、权限失败夹具 | `sdv_file_exists_delete` | sdv | true/false；删除两次成功；权限错误不变 false；`D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/基础设施/系统设计-内核-基础设施-存储模块.md:430-439` |
| J01 成功后重启 | 子进程追加字面 JSON {n:1} 并发出成功 IPC 后被 kill | `sdv_jsonl_ack_survives_process_exit` | sdv | 重开恰有完整 {n:1} 行；`D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/基础设施/系统设计-内核-基础设施-存储模块.md:371-375` |
| J02 同步前等待 | 两条 Append 进入同 batch，可控文件系统暂停 sync | `sdv_jsonl_waits_for_sync` / `ut_jsonl_sync_before_ack` | sdv + ut（内部） | sync 前 0 个成功回执，放行后 2 个；`D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/基础设施/系统设计-内核-基础设施-存储模块.md:377-391` |
| J03 屏障范围 | A/B 已接纳，屏障后 C，可控文件系统暂停 C 的 IO | `sdv_jsonl_barrier_prefix` / `ut_jsonl_barrier_order` | sdv + ut（内部） | barrier 完成时 A/B 已持久，不等待 C；`D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/基础设施/系统设计-内核-基础设施-存储模块.md:377-391` |
| J04 已确认回滚 | 已同步前缀{"n":0}\n；同批两条追加写到一半或sync失败；允许truncate与恢复sync成功；随后追加{"n":3} | `sdv_jsonl_append_rollback` / `ut_jsonl_rollback_stages` | sdv + ut（内部） | 恢复期间无提前回执/读取半行；两条均Io且RolledBack；随后只读到n=0/3，无n=1/2重放；`D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/基础设施/系统设计-内核-基础设施-存储模块.md:377-402` |
| J05 只读损坏 | 合法完整行后加未换行片段，调用 read | `sdv_jsonl_read_does_not_repair` | sdv | 返回格式/恢复错误，磁盘字节完全不变；`D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/基础设施/系统设计-内核-基础设施-存储模块.md:404-418` |
| J06 尾部修复 | 字节 {"n":1}\n{"n":；没有 writer 占用 | `sdv_jsonl_tail_repair` | sdv | 保留字节 {"n":1}\n，removed=5；中间非法完整行拒绝且不变；`D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/基础设施/系统设计-内核-基础设施-存储模块.md:404-418` |
| J07 关闭重开 | Append 被接纳未回执，close 与 reopen 竞争 | `sdv_jsonl_close_reopen` | sdv | close 不早于持久化，关闭后新 writer 可读取前序；`D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/基础设施/系统设计-内核-基础设施-存储模块.md:404-418` |
| J08 读取限额 | 有两条行，各在单行上限内，总字节超过 max_read_bytes | `sdv_jsonl_read_limits` | sdv | ResourceLimit；offset 行偏移不当字节偏移；`D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/基础设施/系统设计-内核-基础设施-存储模块.md:404-418` |
| J09 无法确认恢复/RF2 | 写入失败且truncate/恢复sync/身份核验分别失败，或新文件发布无法确认 | `sdv_jsonl_fault_is_sticky` / `ut_jsonl_fault_retained` | sdv + ut（内部） | 本批UnknownState且保留写入与恢复原因；后续append/read/flush为ResourceFaulted；close释放资源并报告故障；不重放；`D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/基础设施/系统设计-内核-基础设施-存储模块.md:393-402` |
| J10 屏障错误范围 | A已接纳未完成，接纳屏障B；A失败且成功恢复；之后追加C成功并接纳新屏障D | `sdv_jsonl_barrier_reports_rolled_back_append` / `ut_jsonl_barrier_failure_scope` | sdv + ut（内部） | A/B均失败；C/D成功；A只尝试一次，失败摘要随B完成释放；`D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/基础设施/系统设计-内核-基础设施-存储模块.md:393-402` |
| J11 自动残尾恢复 | 文件字节{"n":1}\n{"n":；直接append {n:2}；另测语法完整但无换行尾段、中间非法完整行、超限追加/扫描和恢复同步失败 | `sdv_jsonl_append_repairs_tail` / `ut_jsonl_repair_before_append` | sdv + ut（内部） | 无须显式repair，最终恰有n=1/2；无换行尾段移除；中间损坏和超限拒绝且字节不变；恢复同步前不写n=2/不回成功；无法确认恢复UnknownState并隔离；`D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/基础设施/系统设计-内核-基础设施-存储模块.md:377-418` |
| D01 多借用 | 同库 open 两次，clone 第一个，close 第一个 | `sdv_database_borrow_lifecycle` | sdv | 第一份及 clone Closed，第二份仍可操作；`D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/基础设施/系统设计-内核-基础设施-存储模块.md:213-223` |
| D02 结构初始化 | 声明表(id非空Integer主键,label可空Text)及索引后插入(id=1,label=x)；重复声明；将label声明改为Integer；既有表含重复label，另一声明先建新表再建label唯一索引；另测空/重名/非法列引用 | `sdv_database_schema_initialization` | sdv | 重复后原记录仍在；类型变化Conflict且原label=x；唯一冲突回滚，新表查询TableNotFound；非法声明InvalidQuery且无部分结构；不内置业务表或执行版本升级；`D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/基础设施/系统设计-内核-基础设施-存储模块.md:288-346` |
| D03 DbValue 集合 | Null/i64 MIN/MAX/有限实数/Unicode 文本/Blob；非有限实数 | `sdv_database_value_roundtrip` | sdv | 五类往返精确；NaN/±Inf InvalidQuery/InvalidUpdate；`D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/基础设施/系统设计-内核-基础设施-存储模块.md:225-286` |
| D04 筛选分页/RF5 | id=1/2/3，label=NULL/x/x；NULL筛选；label同值分页offset=1,limit=1；limit=0/超上限；重复/未知字段/错类型和超字节结果 | `sdv_database_query_contract` | sdv | NULL匹配id=1；label=x主键升序页为id=3；零limit空；非法参数InvalidQuery；超上限或字节ResourceLimit；update/delete携带排序/分页拒绝且记录不变；`D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/基础设施/系统设计-内核-基础设施-存储模块.md:225-326` |
| D05 完整更新 | count=10，100 个同期加一回调 | `sdv_database_atomic_increment` | sdv | count=110，回调共100次；`D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/基础设施/系统设计-内核-基础设施-存储模块.md:348-359` |
| D06 更新错误 | 缺主键、NULL、多条件/分页、改主键、未知字段、缺失行 | `sdv_database_atomic_validation` | sdv | InvalidUpdate 或 RecordNotFound，原 count=10；`D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/基础设施/系统设计-内核-基础设施-存储模块.md:348-359` |
| D07 回调错误/RF3 | count=10；闭包 Err/受控 panic；另一个独立库正常写 | `sdv_database_callback_failure` | sdv | 失败库 count=10，闭包1次；其他库不被全局锁阻塞；`D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/基础设施/系统设计-内核-基础设施-存储模块.md:348-367` |
| D08 未知结果/RF2 | 可控 SQLite VFS 产生 commit/rollback 无法证明结果的错误；UT 校验内部决策 | `sdv_database_unknown_quarantine` / `ut_database_commit_unknown` | sdv + ut（内部） | UnknownState；全部借用后续 ResourceFaulted；回调不重试；`D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/基础设施/系统设计-内核-基础设施-存储模块.md:348-359` |
| D09 竞争结果 | 原子 count+1 与普通 update/delete 同库竞争 | `sdv_database_mixed_writes_serial` | sdv | 结果属于两个完整串行次序之一，不出现部分更新；`D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/基础设施/系统设计-内核-基础设施-存储模块.md:348-359` |
| D10 全量计数 | max_query_rows=2；A类3行、B类1行；查询A页、计数A/全表/无匹配，并向count传排序/offset=0/limit=1 | `sdv_database_count_contract` | sdv | A查询2行、计数依次3/4/0；携带任一排序或分页参数InvalidQuery；`D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/基础设施/系统设计-内核-基础设施-存储模块.md:286-326` |
| D11 整组提交 | 同库A/B两表；一次事务Insert A(id=1,value=10)、Update A为11、Insert B(id=1)、Delete A(id=1)、Delete A(id=99) | `sdv_database_transaction_commit` | sdv | 只在提交后返回[1,1,1,1,0]；A空、B仅id=1；不返回中途成功；`D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/基础设施/系统设计-内核-基础设施-存储模块.md:327-336` |
| D12 整组回滚 | B已有id=1；事务Insert A(id=1)、Insert B(id=1)、Delete B(id=1) | `sdv_database_transaction_rollback` | sdv | 第二项Conflict且operation_index=1；A无id=1、B原id=1保留；后续正常事务可成功。补充复用D08故障环境验证提交/回滚未知时全部借用隔离、不自动重放；`D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/基础设施/系统设计-内核-基础设施-存储模块.md:327-336` |
| D13 接纳/竞争/取消 | 缩小操作及字节预算；空组、limit-1/limit/limit+1、后项未知字段/错类型/分页；有效事务受控暂停并竞争普通更新、drop等待及close | `sdv_database_transaction_admission` / `sdv_database_transaction_serialization` | sdv | 空组InvalidQuery；允许边界成功、超限ResourceLimit；非法组无目标修改；有效组不交错，close待实际结束，取消不撤销已接纳事务；`D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/基础设施/系统设计-内核-基础设施-存储模块.md:327-336` |
| R11/RF4 路径替换竞态 | 预留和实际打开之间替换父目录/目标身份 | `sdv_parent_identity_swap_rejected` | sdv | 冲突/非法位置，旁路目标字节不变；`D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/基础设施/系统设计-内核-基础设施-存储模块.md:199-209` |
| 内部计数溢出 | usize::MAX 预算累计再加1 | `ut_budget_overflow_rejects` | ut（内部） | checked add 失败，无槽位和字节泄漏；`D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/基础设施/系统设计-内核-基础设施-存储模块.md:471-494` |

journal mode 的枚举回归由 `sdv_database_value_roundtrip` 配套配置表驱动覆盖四个允许值 Wal/Delete/Truncate/Persist，以及序列化原始配置 off/memory/未知值拒绝；OrderDirection 同样覆盖 Asc/Desc 和无效解析值。不同 journal mode 与 SQLite 外键/synchronous 配置组合逐项验证实际 pragma，不用只测 WAL 代替集合。

## Review Focus

最多五类，其余业务输入不归本层；每类都归已有实现任务的测试，不新增独立“审查修复任务”。

1. **RF1 普通文件跨进程完整替换**。两个进程先后发布不同字节，成功读取只得到完整版本，最终得到最后完成替换的版本。见 R09。
2. **RF2 提交已可能发生但回执失败**：rename后同步失败、JSONL写入且无法确认恢复、DB commit/rollback不确定；未知结果不报告未写入、不自动重试。JSONL只有原长度及同步确认成功才报告RolledBack，覆盖屏障仍失败。测试F03/J04/J09/J10/D08，分别归1.9/1.11/1.13。
3. **RF3 同步回调重入/失败**：明确禁止重入，错误/panic 回滚且回调一次；独立资源可继续。测试 D07，归 1.13；不承诺强制终止永不返回的恶意闭包。
4. **RF4 路径身份切换**：核验后父目录被替换或别名重开；不能写入旁路目标。测试 `sdv_parent_identity_swap_rejected`，归 1.7。
5. **RF5 结构化结果与内存**：NULL、BLOB、未知/重复过滤字段、排序同值和结果超限；值语义明确、页序稳定、不先无限收集。测试 D03/D04，归 1.13。
