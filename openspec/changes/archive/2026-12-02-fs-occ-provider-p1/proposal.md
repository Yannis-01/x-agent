## Why

当前 fs L2 按 DSH 的 fs seam 翻译实现：先读后改由一个零服务的事件插件 `FsObservationPolicyPlugin` 通过 `fs/write-intent`、`fs/observed` 等事件完成，读取状态与真正的 I/O 通过异步事件解耦。CodeAgent 的自动审查已证实这种解耦会产生两类竞态（会话结束后的在途结果重建基线、迟到的旧版本覆盖新版本），修复又引入了时间戳与墓碑表。CodeAgent 工具设计（3.4.6 文件操作工具组）把先读后改定为 fail-closed 的 OCC 不变量，要求读取状态含内容指纹与已读行范围，并由 `FileStore` 底座持有。重写的第十篇详细设计（3.1.6）据此决定：读取状态搬进文件服务、在同一把目标锁内登记与校验，去掉独立观测插件、fs 事件和 `FileSystemClient` 间接层。

## What Changes

- 能力面 trait `FsBackend` 更名 `FileStore`，新增分页读取 `read_text_range`、模型驱动入口 `read_text_for` / `read_text_range_for` / `write_text_for`、读取状态方法 `probe_read_state` / `record_read_state` / `end_session`、第三写入方入口 `direct_edit`。
- 新增 `ReadStateStore` 模块：按会话存放 `FsReadState { version, content_hash, mtime, range, read_at }`，每会话 LRU 有界；读取完成时在目标锁内核对路径版本与会话代次后登记；`write_text_for` 在锁内从读取状态推导意图并校验部分视图；写后以新内容登记完整视图；`direct_edit` 使该目标的基线失效。
- 删除 `FsObservationPolicyPlugin` 组件、`fs/write-intent` / `fs/edit-intent` / `fs/observed` / `fs/session-ended` 四个事件、`tool-execution` 中的 `FileSystemClient`。bootstrap 直接持有 `FileSystemService`，会话归档 / 删除后调用 `end_session`。
- Profile 配置节 `core_primitives.fs.*` 迁至顶层 `fs.*`；观测策略配置替换为 `fs.read_state.{max_entries, max_bytes}`。
- 保留 `FileAccessPolicyPlugin` 不变，受限模式围栏同样覆盖 `write_text_for` 与 `direct_edit`。

明确不做：编辑历史备份（`history_*`）、编码探测模块（`detect_encoding` / `FsEncoding`）、UTF-16 支持、权限模式映射、沙箱 `allowWrite` 接入、面向模型的文件工具。这些在 3.1.6 附 B 列为后续项，当前没有消费者。

## Capabilities

### New Capabilities
- `fs-read-before-write`: 模型驱动写入必须基于本会话读过且此后未变的内容；覆盖未读拒绝、陈旧检测、部分视图、会话结束、第三写入方失效，以及可信内部调用不受影响。
- `fs-paginated-read`: 按行窗口读取文本，返回带截断标志与总行数的切片，越界与字节门限有确定行为。
- `fs-service-surface`: `codeagent.fs` 的读取状态查询与会话清理入口；新鲜度判定不依赖任何事件监听方；受限围栏对模型驱动写入生效。
- `fs-profile-config`: 顶层 `fs.*` Profile 配置节的解析与校验。

### Modified Capabilities

（无既有 openspec 规格。）

## Impact

- `core-contracts`：`fs.rs` 新增 `FsReadState` / `FsLineRange` / `FsTextSlice`；`config` 的 `core_primitives` 节改为 `fs`。
- `core-services`：`base/file_system.rs` 的 trait 与服务门面；删除事件类型。
- `fs` L2 crate：新增 `file_system/read_state.rs`、`text.rs` 分页读取、`mutation.rs` 的 `write_text_for` / `direct_edit`；删除 `plugin/fs_observation_policy.rs`；测试重组。
- `tool-execution`：删除 `file_system.rs` 客户端及其依赖。
- `core-bootstrap`：`ServerState.file_system` 改为持有 `FileSystemService`；会话归档 / 删除改为调用 `end_session`。
- 文档：`docs/codeagent-architecture.md` 内置文件系统一节。
