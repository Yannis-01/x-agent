## Context

当前 `fs` L2（crate `codeagent-plugin-fs`）已按旧设计落地：`FileSystemPlugin` 提供本地 / 受限后端、目标锁与目录句柄绑定的原子发布；先读后改由独立组件 `FsObservationPolicyPlugin` 通过四个 `fs/*` 事件完成；`tool-execution` 里的 `FileSystemClient` 负责编排事件。CodeAgent 自动审查指出事件解耦带来的两类竞态，修复引入了 `started_at` / `completed_at` 与墓碑表。重写的第十篇详细设计决定把读取状态搬进 provider（见 proposal.md - Why）。

现有可复用的基础：`core-contracts::fs` 的 `FsTarget` / `FsVersion` / `FsWriteIntent` / `FsError` 词汇；`TargetLocks`（等待响应取消）；`ParentDir` + `StagedFile` 原子发布；`SandboxedBackend` 围栏；`literal_edit` 的字节保持实现；`FileAccessPolicyPlugin`。本 change 不改这些的行为，只在其上增加读取状态与模型驱动入口。

### 横切约定

策略: 自主设计
参考源: 无

- 读取状态的登记、版本比对、发布与基线刷新全部在同一把 `targetKey` 锁内完成；读取本身不持锁，只在登记基线时短暂持锁并核对路径版本与会话代次。
- 模型驱动入口一律带 `owner: &FsMutationOwner`；可信内部入口不带 owner，意图由调用方显式给出。两类入口共用围栏、锁与发布路径。
- 任何拒绝路径零部分写入；`CreateIfAbsent` 保持不覆盖语义。
- 不引入事件：`core-services::base::file_system` 不再含任何 `Event` 实现；审批与 deny 继续走工具运行时既有的 `before` 瀑布，本 change 不涉及。
- 生产代码不 `panic`、不对用户输入 `unwrap`、字节累计使用检查加法；错误以 `FsError` 稳定码返回。
- 测试放在 crate 的 `tests/`，单元测试经 `#[cfg(test)] #[path]` 挂到源模块；`src/` 内不放测试文件。
- Cordis 适配只出现在 `src/plugin.rs` 与 `src/plugin/`；后端实现模块不依赖 Cordis 类型。
- 配置校验错误以字段路径（`fs.cwd`、`fs.read_state`）报告，拒绝时不部分信任畸形配置。

### 知识路由

tags: []
routed_skills: []

（`rb-knowledge-routing` skill 未安装，无法查询路由表；本 change 不涉及 FFI 新增，异步与文件 I/O 沿用既有模式。）

## Goals / Non-Goals

**Goals:**
- 读取状态与版本判定在 provider 的目标锁内成立，迟到读取与会话结束竞态在结构上不可能发生。
- `FileStore` trait 成为工具设计 3.4.6 所声明的 `FileStore` 消费面正本（本 change 落地与先读后改相关的部分）。
- 删除独立观测组件、fs 事件与 `FileSystemClient`，组合根直接持有 `FileSystemService`。

**Non-Goals:**
- 编辑历史、编码探测模块、UTF-16、权限模式映射、沙箱 `allowWrite` 接入、面向模型的工具。
- `FsEditIntent` / `edit_text` 的可信字面编辑语义保持不变。

## Decisions

### 文件结构

| 文件 | 职责 | 依据 | 归属任务 |
|---|---|---|---|
| `crates/core/contracts/core-contracts/src/fs.rs` | 新增 `FsLineRange`、`FsReadState`、`FsTextSlice` | `specs/fs-read-before-write/spec.md:7-21`、`specs/fs-paginated-read/spec.md:7-16` | 1 |
| `crates/core/contracts/core-contracts/src/config/file_system.rs` | Profile `core_primitives` 节改为顶层 `fs`；`FsObservationProfile` 替换为 `FsReadStateProfile` | `specs/fs-profile-config/spec.md:7-27` | 5 |
| `crates/core/contracts/core-contracts/src/config/profile.rs` | `Profile.fs` 字段与序列化跳过规则 | `specs/fs-profile-config/spec.md:7-16` | 5 |
| `crates/core/contracts/core-contracts/src/config/validation.rs` | `fs.*` 字段路径校验 | `specs/fs-profile-config/spec.md:18-27` | 5 |
| `crates/core/contracts/core-services/src/base/file_system.rs` | `FsBackend` 更名 `FileStore`，新增分页读取、`*_for`、读取状态与 `direct_edit` 方法；删除事件类型 | `specs/fs-service-surface/spec.md:7-34` | 1 |
| `crates/core/plugins/infrastructure/fs/src/file_system/read_state.rs` | `ReadStateStore`：每会话 LRU、代次、登记与意图推导 | `specs/fs-read-before-write/spec.md:7-83` | 2 |
| `crates/core/plugins/infrastructure/fs/src/file_system/text.rs` | 按行窗口读取与字节门限截断 | `specs/fs-paginated-read/spec.md:7-46` | 3 |
| `crates/core/plugins/infrastructure/fs/src/file_system/mutation.rs` | `write_text_for` 的意图推导与写后基线；`direct_edit` 与基线失效 | `specs/fs-read-before-write/spec.md:22-83` | 3 |
| `crates/core/plugins/infrastructure/fs/src/plugin/file_system.rs` | 组装 `ReadStateStore`，实现新 trait 方法与 `end_session`，读取 `fs.read_state` 配置 | `specs/fs-service-surface/spec.md:7-24` | 4 |
| `crates/core/plugins/infrastructure/fs/src/plugin/fs_observation_policy.rs` | 删除 | `specs/fs-service-surface/spec.md:18-23` | 4 |
| `crates/core/plugins/infrastructure/fs/src/plugin.rs`、`src/lib.rs` | 导出更新 | `specs/fs-service-surface/spec.md:18-23` | 4 |
| `crates/core/plugins/infrastructure/fs/tests/fs_read_state.rs` | 先读后改集成套件 | `specs/fs-read-before-write/spec.md:7-83` | 2 |
| `crates/core/plugins/infrastructure/fs/tests/fs_paginated_read.rs` | 分页读取集成套件 | `specs/fs-paginated-read/spec.md:7-46` | 3 |
| `crates/core/plugins/infrastructure/fs/tests/fs_service_surface.rs` | 读取状态查询、无监听方写入、围栏覆盖集成套件 | `specs/fs-service-surface/spec.md:7-34` | 4 |
| `crates/core/plugins/infrastructure/fs/tests/unit/file_system/read_state.rs` | `ReadStateStore` 单元测试 | `specs/fs-read-before-write/spec.md:48-57` | 2 |
| `crates/core/plugins/infrastructure/configuration-and-feature-flags/tests/configuration.rs` | `fs.*` 配置解析与校验用例 | `specs/fs-profile-config/spec.md:7-27` | 5 |
| `crates/core/plugins/tools-and-extensions/tool-execution/src/file_system.rs`、`src/lib.rs`、`Cargo.toml` | 删除 `FileSystemClient` 及其依赖 | `specs/fs-service-surface/spec.md:18-23` | 4 |
| `crates/core/bootstrap/src/models/session_ports.rs`、`src/models.rs`、`src/service/runtime_plugins/file_system.rs`、`src/session_lifecycle.rs` | 组合根持有 `FileSystemService`，归档 / 删除后调用 `end_session` | `specs/fs-read-before-write/spec.md:48-57` | 4 |
| `crates/core/bootstrap/tests/unit/session_lifecycle/tests.rs`、`tests/file_system.rs` | 用服务调用替代事件断言 | `specs/fs-read-before-write/spec.md:48-57` | 4 |
| `docs/codeagent-architecture.md` | 内置文件系统一节改为读取状态在 provider 内、无 fs 事件 | `specs/fs-service-surface/spec.md:18-23` | 6 |

### D1-1. 读取状态归 provider，不归独立组件

`ReadStateStore` 是 `file_system/` 下的普通模块，由 `ManagedFileSystem` 持有，随 provider 代次创建与销毁。

备选一：保留独立组件，但把状态搬进 provider 并用事件同步。仍需事件往返，竞态修复复杂度不变，否决。备选二：保留独立组件并以服务方式暴露状态。provider 每次写入要跨组件查状态，锁不在同一处，否决。

### D1-2. 信任边界用方法名表达

`FileStore` 同时提供可信入口（`read_text` / `read_text_range` / `write_text` / `edit_text` / `direct_edit`）与模型驱动入口（`read_text_for` / `read_text_range_for` / `write_text_for`）。后者带 `owner`，provider 自行推导意图。

备选：单一入口加 `require_observation` 开关（现状）。开关由调用方决定，模型驱动调用方漏传就退化为无条件写，否决。

### D1-3. 意图推导规则

`write_text_for(owner, target, content, touched)` 在锁内按以下顺序判定，命中即返回：

1. 围栏（仅 sandboxed）：`resolve(context)` → `checked_target`，失败返回 `AccessDenied` / `StaleVersion` / `Unavailable`。
2. `existing = stat_at(parent, name)`；`state = probe_read_state(owner, target)`。
3. `state` 为 `None`：`existing` 存在 → `NotObserved`；不存在 → `intent = CreateIfAbsent`。
4. `existing.version != state.version` → `StaleVersion`。
5. `state.range` 为 `Some(r)`：`touched` 为 `None` 或不满足 `1 <= start <= end` 或不满足 `r.start <= start && end <= r.end` → `NotObserved`。
6. 否则 `intent = ReplaceIfVersion{state.version}`。
7. 发布成功后 `record_read_state(owner, target, {new_version, sha256(content), mtime, None, now})`。

备选：由工具层传入意图。工具层是可信代码，但模型驱动路径的意图不应依赖调用方记得查状态，否决。

### D1-4. 读取后登记基线的顺序

`read_text_range_for` / `read_text_for`：在锁外打开句柄并读取，`fstat` 取 `version`；读取完成后再次 `fstat` 核对句柄版本未变；然后 `acquire(target)`，核对路径当前版本 `== version` 且 `owner` 的会话代次未变，才 `record_read_state`，随后释放锁。任一核对失败返回 `StaleVersion` 且不登记。

因为写入的发布与基线登记也在同一把锁内，迟到的读取必然在路径版本核对处失败，不需要时间戳排序。

### D1-5. 会话代次与第三写入方

`ReadStateStore` 为每个会话维护单调递增的 `generation`。`read_*_for` 开始时捕获 `(session, generation)`，登记时核对；`end_session(session)` 递增代次并清空该会话条目，其他会话不受影响。`direct_edit` 没有 owner，成功后删除所有会话中该 `target_key` 的条目，使基于旧读的写入在下一次 `write_text_for` 时命中规则 3（`NotObserved`）或规则 4（`StaleVersion`，若条目已被其他读取重建）。

### D1-6. 分页读取语义

`FsLineRange { start, end }` 为 1-based 闭区间。读取按 `\n` 切分，`\r` 保留在返回文本中；`total_lines` 为 `\n` 的个数，文件以 `\n` 结尾时最后一行不计入总行数。`end` 超过 `total_lines` 时收窄到 `total_lines`。字节门限：逐行累加 `line.len() + 1`，下一行会超过 `byte_limit` 时停止，`truncated = true`，有效范围收窄到实际返回的最后一行。`start < 1`、`end < start`、`start > total_lines` 返回 `NotFound`。空文件 `total_lines = 0`，任何范围均 `NotFound`。

### D1-7. LRU 与容量

每会话 `LinkedHashMap<FsTargetKey, FsReadState>`，`max_entries` 默认 100、`max_bytes` 默认 25 MiB，字节按 `content_hash` 对应的已读内容长度计。插入新条目超限时淘汰最旧条目并记 `read_state.evicted` 指标。淘汰后的写入按"未见"处理（`NotObserved`），fail-closed。

### D1-8. 配置节迁移

`Profile.core_primitives: CorePrimitives` 替换为 `Profile.fs: FileSystemProfile`，`skip_serializing_if = "FileSystemProfile::is_default"`。`FileSystemProfile.observation_policy: FsObservationProfile` 替换为 `read_state: FsReadStateProfile { max_entries, max_bytes }`。校验路径 `core_primitives.fs.*` 改为 `fs.*`。`ensure_stricter` 不涉及 `fs.*`。

## Risks / Trade-offs

- [读取状态不可被外部审计] → 保留 `probe_read_state` 供工具层诊断；审计归工具运行时瀑布，不属本层。
- [LRU 淘汰导致长会话频繁重读] → 默认 100 条 / 25 MiB 与工具设计一致；可配置。
- [`write_text_for` 对部分视图要求 `touched`] → 工具层做匹配时已知匹配位置；`Write` 整文件场景要求完整视图，符合工具设计"部分视图编辑未读区域不放行"。
- [`direct_edit` 使所有会话基线失效] → sed 直写是低频窄形式，失效后模型重读一次即可。
- [删除事件影响未知监听方] → Core 内无监听方（已核对 `FsWriteIntentEvent` 等仅被观测插件与客户端引用）。

## Migration Plan

1. 契约与服务槽先行（任务组 1），此时 provider 尚未实现新方法，编译以默认实现兜底不了，故任务组 1 与任务组 4 在同一提交内完成编译闭环；中间状态不单独提交。
2. 任务组 2、3 在 provider 内落地读取状态与分页读取。
3. 任务组 5 迁移配置节；旧键 `core_primitives.fs` 直接删除，无已发布 Profile 依赖。
4. 回滚：整体 revert 本 change；无持久化数据，无需数据迁移。

## Test Design

### 测试策略
- 单元测试: `tests/unit/file_system/read_state.rs` 经 `#[cfg(test)] #[path]` 挂到 `file_system/read_state.rs`，覆盖 LRU 淘汰、代次核对、`direct_edit` 失效。
- 集成测试: `tests/fs_read_state.rs`、`tests/fs_paginated_read.rs`、`tests/fs_service_surface.rs` 通过公开 `FileSystemService` 验证；配置用例放在 `configuration-and-feature-flags` 的既有 `tests/configuration.rs`。

### Spec → Test 映射

| 行为 | 前置 | Test Function | Type | 期望值 |
------|------|---------------|------|--------|
| 已存在文件未读即写被拒 | local 后端，文件内容 `old`，会话无记录 | `fs_read_state::sdv_write_without_read_is_rejected_and_leaves_the_file_untouched` | sdv | `Err(NotObserved)`，文件仍为 `old` `[specs/fs-read-before-write/spec.md:10-12]` |
| 目标不存在时创建 | 路径不存在 | `fs_read_state::sdv_write_to_missing_target_creates_it` | sdv | `operation == Create`，内容 `new` `[specs/fs-read-before-write/spec.md:14-16]` |
| 读后写成功 | `read_text_for` 后文件未变 | `fs_read_state::sdv_write_after_read_updates_the_file` | sdv | `operation == Update`，内容 `new` `[specs/fs-read-before-write/spec.md:18-20]` |
| 外部修改后写入陈旧 | 读后以 `std::fs::write` 改为 `external` | `fs_read_state::sdv_external_change_after_read_is_stale_and_preserved` | sdv | `Err(StaleVersion)`，内容仍为 `external` `[specs/fs-read-before-write/spec.md:25-27]` |
| 连续写入不重读 | 读后写 `first`，再写 `second` | `fs_read_state::sdv_consecutive_writes_refresh_the_baseline` | sdv | 两次均 `Ok`，内容 `second` `[specs/fs-read-before-write/spec.md:29-31]` |
| 部分视图无 touched | 5 行文件，`read_text_range_for(2..3)`，`write_text_for(_, None)` | `fs_read_state::sdv_partial_read_without_touched_range_is_rejected` | sdv | `Err(NotObserved)` `[specs/fs-read-before-write/spec.md:36-38]` |
| touched 在已读范围内 | 同上，`Some(2..3)` | `fs_read_state::sdv_touched_range_inside_partial_read_is_accepted` | sdv | `Ok` `[specs/fs-read-before-write/spec.md:40-42]` |
| touched 越出已读范围 | 同上，`Some(2..4)` | `fs_read_state::sdv_touched_range_outside_partial_read_is_rejected` | sdv | `Err(NotObserved)` `[specs/fs-read-before-write/spec.md:44-46]` |
| 会话结束后写入 | 读后 `end_session(session)` | `fs_read_state::sdv_end_session_drops_the_session_records` | sdv | `Err(NotObserved)` `[specs/fs-read-before-write/spec.md:51-53]` |
| 其他会话不受影响 | A、B 同时读，`end_session(A)` | `fs_read_state::sdv_end_session_leaves_other_sessions_untouched` | sdv | B 的 `write_text_for` 为 `Ok` `[specs/fs-read-before-write/spec.md:55-57]` |
| 直接编辑后写入陈旧 | 读后 `direct_edit(old→new)` | `fs_read_state::sdv_direct_edit_after_read_makes_the_write_stale` | sdv | `Err(StaleVersion)` `[specs/fs-read-before-write/spec.md:62-64]` |
| 直接编辑匹配失败 | `old_string` 不存在；`old_string` 出现两次且 `replace_all=false` | `fs_read_state::sdv_direct_edit_match_failures_leave_the_file_untouched` | sdv | `Err(EditNotFound)` / `Err(AmbiguousEdit)`，内容不变 `[specs/fs-read-before-write/spec.md:66-68]` |
| 直接编辑保持行尾 | 内容 `a\r\nb\r\nc\n`，`b→B` | `fs_read_state::sdv_direct_edit_preserves_line_endings_outside_the_match` | sdv | 内容 `a\r\nB\r\nc\n` `[specs/fs-read-before-write/spec.md:70-72]` |
| 可信无条件写入 | 无读记录，`write_text(Unconditional)` | `fs_read_state::sdv_unconditional_trusted_write_needs_no_read` | sdv | `Ok` `[specs/fs-read-before-write/spec.md:77-79]` |
| 可信读取不登记 | `read_text` 后 `write_text_for(_, None)` | `fs_read_state::sdv_trusted_read_records_nothing` | sdv | `Err(NotObserved)` `[specs/fs-read-before-write/spec.md:81-83]` |
| 窗口在文件内 | 100 行 `l1..l100`，范围 10..20，门限 4096 | `fs_paginated_read::sdv_window_inside_the_file_returns_the_requested_lines` | sdv | text 为 `l10\n..l20\n`，range 10..20，`truncated=false`，`total_lines=100` `[specs/fs-paginated-read/spec.md:10-12]` |
| 窗口越过文件尾 | 范围 90..200 | `fs_paginated_read::sdv_window_past_the_end_is_clamped_to_the_last_line` | sdv | text 为 `l90\n..l100\n`，range 90..100，`truncated=false` `[specs/fs-paginated-read/spec.md:14-16]` |
| 字节门限截断 | 范围 10..20，门限 12 | `fs_paginated_read::sdv_byte_limit_truncates_at_a_line_boundary` | sdv | text `l10\nl11\nl12\n`，range 10..12，`truncated=true` `[specs/fs-paginated-read/spec.md:21-23]` |
| 起始行小于 1 | 范围 0..5 | `fs_paginated_read::sdv_window_start_below_one_is_rejected` | sdv | `Err(NotFound)` `[specs/fs-paginated-read/spec.md:28-30]` |
| 结束行小于起始行 | 范围 5..2 | `fs_paginated_read::sdv_window_end_before_start_is_rejected` | sdv | `Err(NotFound)` `[specs/fs-paginated-read/spec.md:32-34]` |
| 起始行超过总行数 | 100 行文件，范围 101..110 | `fs_paginated_read::sdv_window_start_past_the_last_line_is_rejected` | sdv | `Err(NotFound)` `[specs/fs-paginated-read/spec.md:36-38]` |
| 窗口读取登记范围 | 5 行文件，`read_text_range_for(2..3)` | `fs_paginated_read::sdv_window_read_for_records_the_effective_range` | sdv | `probe_read_state.range == Some(2..3)` `[specs/fs-paginated-read/spec.md:43-45]` |
| 读前无记录 | 无 | `fs_service_surface::sdv_probe_read_state_reports_nothing_before_and_a_complete_view_after_a_read` | sdv | 读前 `None`；读后 `range == None`，`content_hash == sha256("hello\n")` `[specs/fs-service-surface/spec.md:10-16]` |
| 无监听方也能读后写 | 运行时只挂 `FileSystemPlugin` | `fs_service_surface::sdv_read_then_write_succeeds_without_any_event_listener` | sdv | `Ok`，文件内容更新 `[specs/fs-service-surface/spec.md:21-23]` |
| 围栏拒绝模型驱动写入 | sandboxed，策略根 R，目标在 R 外 | `fs_service_surface::sdv_fenced_write_for_outside_the_writable_root_is_denied` | sdv | `Err(AccessDenied)`，文件未创建 `[specs/fs-service-surface/spec.md:28-30]` |
| 围栏拒绝直接编辑 | 同上，目标已存在 | `fs_service_surface::sdv_fenced_direct_edit_outside_the_writable_root_is_denied` | sdv | `Err(AccessDenied)` `[specs/fs-service-surface/spec.md:32-34]` |
| 顶层 fs 节解析 | YAML `fs: {backend: local, cwd: /tmp}` | `configuration::sdv_fs_section_parses_at_the_top_level` | sdv | `backend == Local`，`cwd == Some("/tmp")` `[specs/fs-profile-config/spec.md:10-12]` |
| 旧键被拒 | YAML `core_primitives: {fs: {backend: local}}` | `configuration::sdv_former_core_primitives_key_is_rejected` | sdv | `Err`，消息含 `core_primitives` `[specs/fs-profile-config/spec.md:14-16]` |
| 相对 cwd 被拒 | `fs.cwd: relative/dir` | `configuration::sdv_relative_fs_cwd_is_rejected_with_its_field_path` | sdv | `Err`，字段 `fs.cwd` `[specs/fs-profile-config/spec.md:21-23]` |
| 读状态上限越界 | `fs.read_state.max_entries: 8` | `configuration::sdv_read_state_limit_below_the_minimum_is_rejected` | sdv | `Err`，字段 `fs.read_state` `[specs/fs-profile-config/spec.md:25-27]` |
| 会话结束后迟到的登记被忽略 | 读开始时捕获代次，`end_session` 后以旧代次登记 | `read_state::tests::ut_record_after_end_session_is_ignored` | ut（内部） | `probe_read_state` 仍为 `None` |
| LRU 淘汰最旧条目 | `max_entries = 16`，依次登记 17 个目标 | `read_state::tests::ut_lru_evicts_the_oldest_entry` | ut（内部） | 第一个目标 `None`，第 17 个 `Some` |
| 直接编辑使所有会话失效 | 两个会话各登记同一目标，`direct_edit` 后 | `read_state::tests::ut_direct_edit_invalidates_every_session_for_the_target` | ut（内部） | 两会话 `probe_read_state` 均为 `None` |
| touched 范围非法 | 部分视图 2..3，`Some(0..1)`、`Some(3..2)` | `fs_read_state::sdv_invalid_touched_range_is_rejected` | sdv | `Err(NotObserved)` |
| 空文件读取后可写 | 空文件，`read_text_for` 后 `write_text_for(_, None)` | `fs_read_state::sdv_empty_file_read_is_a_complete_view` | sdv | `Ok`，`operation == Update` |
| CRLF 文件分页 | 内容 `a\r\nb\r\nc`，范围 1..2 | `fs_paginated_read::sdv_crlf_file_keeps_carriage_returns_in_the_slice` | sdv | text `a\r\nb\r\n`，`total_lines == 2` |
| 直接编辑目标缺失 | 路径不存在 | `fs_read_state::sdv_direct_edit_on_missing_file_is_not_found` | sdv | `Err(NotFound)` |

## Review Focus

1. **基线被 LRU 淘汰后的写入**。输入：`max_entries = 16` 的会话读过文件 A 后又读了 16 个其他文件，再对 A 调用 `write_text_for`。期望：`Err(NotObserved)`，文件不变。落在任务 2.1 / 2.2 的 `lru_evicts_the_oldest_entry` 与集成用例 `write_without_read_is_rejected_and_leaves_the_file_untouched` 同一判定路径。
2. **非法 `touched` 范围**。输入：部分视图 2..3，`touched = Some(0..1)` 或 `Some(3..2)`。期望：`Err(NotObserved)`。落在任务 3.1 的 `invalid_touched_range_is_rejected`。
3. **空文件与无尾随换行的文件**。输入：空文件 `read_text_for` 后写；`a\nb`（无尾随换行）范围 1..2。期望：空文件为完整视图可写；`a\nb` 返回 `a\nb` 且 `total_lines == 2`。落在任务 3.1 的 `empty_file_read_is_a_complete_view` 与 `crlf_file_keeps_carriage_returns_in_the_slice`（后者顺带断言无尾随换行计数）。
4. **`direct_edit` 目标不存在**。输入：路径不存在。期望：`Err(NotFound)`，不创建文件。落在任务 3.1 的 `direct_edit_on_missing_file_is_not_found`。

剩余候选（并发写入交错、等待锁取消、目录句柄绑定）已被既有套件 `only_one_writer_can_replace_the_same_observed_version`、`a_cancelled_waiter_leaves_the_queue_and_keeps_the_table_clean`、`publication_is_relative_to_the_verified_directory_and_matches_path_stats` 覆盖，本 change 不改这些路径。
