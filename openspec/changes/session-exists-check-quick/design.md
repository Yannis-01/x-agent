## Context

`TranscriptApi` 与 `SessionApi` 定义在 CodeAgentContracts，Core 侧（session 插件、HTTP/SDK 适配）只持有 `Box<dyn TranscriptApi>` / `dyn SessionApi`，新增的存在性检查必须是 trait 方法才能被这些调用方使用。契约仓 PR：CodeAgentContracts !152。

Core 的 `Transcript`（`session-management/src/codeagent/transcript/transcript.rs`）维护候选后端、会话级选型表和待落盘登记表。兼容插槽的 Core 实现曾随 36165578f（!579）合入，后被 29e2005e9（!593，回退 AgentKernel 执行切换）整体回退，契约保留而实现缺失。本次以该提交为基线恢复，并叠加此后的演进（待落盘登记、`get_transcript_path`、注册冲突只告警不刷信息日志）。

## Decisions

### D1 存在性检查是带缺省实现的契约方法

- 契约仓为 `TranscriptApi` 与 `SessionApi` 各加 `session_exists`，返回 `BoxFuture<Result<bool, _>>`；带缺省实现，现有实现方不受影响。
- 契约不含判定逻辑：两个缺省实现一律返回「不支持」（转录端口 `BackendError`，会话端口 `Internal`），与仓内其他缺省方法的约定一致。
- 判定逻辑全部在 Core：转录侧接入待落盘状态与兼容插槽导入，会话侧接入进程内注册表。

### D2 转录层按「待落盘 → 主后端 → 插槽」的顺序判定

- 待落盘的会话（`PendingInits` 里有登记）已经创建，直接回答存在，不访问任何后端或插槽。
- 「主后端持有」指选型表已登记，或某个候选后端上已有该会话的转录（`find_existing`，导入未完成的半成品不算）。持有时直接回答存在，不触发翻译。
- 主后端都不持有时调用 `import_from_compat`：按注册顺序取第一个 `is_compatible` 的插槽，`transcript_translate` 后逐条写入首个候选后端，登记选型，回答存在；没有插槽承接时回答不存在。
- 判定不依赖「只有一个候选后端就直接路由」的回退：该回退在单后端下会让不存在的会话也被路由，因此存在性检查始终显式探测主后端。

### D3 完整恢复 !579 的插槽行为，存在性检查复用同一套导入

- 注册表：`compat::register` / `compat::unregister` 与主后端共用同一套规则（按 `kind()` 去重，同配置指纹幂等重注册），注册冲突只记一条告警。
- 路由：`backend_for` 在已选型之后，有插槽时先 `find_existing`，再 `import_from_compat`；没有插槽时沿用原先的直接路由（唯一候选后端直接承接），不为检查而探测磁盘。
- 列表：`list_transcripts` 与 `list_session_ids` 并入插槽会话，同一会话以主后端为准。
- 删除：`delete_transcript` 不触发导入；会话仍被插槽持有时先让插槽清除旧数据，清不掉就报错（见 D7），不登记任何「已删除」记录。
- 断点续传：导入条目带 `transcript-compat-import:<序号>` 幂等键；中途失败把会话记为「导入未完成」，`find_existing` 不把它当成已有转录，下次访问重新进入导入并由幂等键跳过已写入的条目。

### D4 定位转录文件不触发导入

`get_transcript_path` 在契约里承诺只做定位。实现改为只在主后端已持有会话时定位（`existing_backend`，不导入），待落盘会话按登记的落点由已选型或首个候选后端推导路径。导入只发生在读写类接口与存在性检查上。

### D5 会话层先查注册表，再问转录

`Session::session_exists`（`queries.rs`）：注册表里有该会话即存在（含禁用持久化、尚未落盘的会话）；注册表锁不跨 `await`，查表只取是否存在。未登记时调用转录端口的 `session_exists`，转录错误映射为 `SessionError::Transcript`。

### D6 错误与边界

- 会话 ID 非法：转录层探测时后端返回 `BackendUnavailable`，按不存在处理，与契约文档一致。
- 导入失败、翻译失败、I/O 失败：原样返回 `TranscriptError`；翻译结果为空按插槽故障报 `BackendError`，且不在主后端上留下空转录。
- 日志只保留两类事件：注册冲突告警（沿用既有事件名，插槽另起 `transcript_compat_store_already_registered`）和导入完成的信息日志 `transcript_compat_imported`（带插槽类别）。

### D7 导入成功后把旧数据交接进会话数据目录

插槽不承接写入，旧数据一直留在插槽里，带来两个问题：删除会话时删不掉旧数据，只能靠进程内的「已删除」标记隐藏，重启后会话重新出现；`cd` 迁移转录时旧数据也不会跟着走。用户确认改为：导入成功后由插槽把旧会话文件搬进会话数据目录。

- 契约新增 `TranscriptCompatibleBackend::handover_transcript(session_id, directory)`，返回「是否已搬走」；缺省返回 `Ok(false)`（不搬运），与 `transcript_path` 缺省返回 `Ok(None)` 是同一写法，契约不含逻辑（CodeAgentContracts !160）。
- 交接目录由转录层准备：主后端 `transcript_path` 给出转录文件位置时，取其所在项目目录下的 `<会话 ID>/compat`。这正是 JSONL 后端的会话目录：`cd` 迁移时整个会话目录随主文件一起搬走，删除时随主文件一起删除，旧文件因此自动获得同样的生命周期。使用 `compat` 子目录，避免与主后端放在会话目录下的内容（如子代理转录）冲突。
- 主后端定位不到转录文件（内存后端、SQLite）时没有合理的落点，不调用交接，会话按仍被插槽持有处理。
- 交接不是导入的一部分：插槽返回 `Ok(false)` 或返回错误时，转录已经在主后端上，导入照样成功，会话继续走列表合并与删除隐藏。交接失败只记一条告警，不回滚导入。
- 会话删除而插槽仍持有它时（从未导入，或插槽不搬运），转录层不知道旧数据存在哪里，无法代为删除，因此契约同时新增 `TranscriptCompatibleBackend::delete_transcript(session_id)`，返回「是否持有并已清除」，缺省返回 `Ok(false)`。删除时先对每个仍持有该会话的插槽调用它，再删除主后端上的转录；插槽清除失败时原样返回它的错误，插槽持有却不清除时返回 `BackendError`。不设进程内的「已删除」标记：这种标记重启即失效，被「删除」的会话会重新出现，删除要么真的删掉旧数据，要么报错。
- 顺带修正：删除主后端上的转录后清除选型登记，否则 `session_exists` 会只凭登记回答「存在」，同一 ID 重建时也会跳过创建。

## 文件结构

| 文件 | 变更 |
| --- | --- |
| `crates/core/plugins/context-management/session-management/src/codeagent/transcript/transcript.rs` | 恢复插槽字段与路由接线；`register_store` / `unregister_store` 改用共用注册表函数；新增 `register_compat_store` / `unregister_compat_store`、`existing_backend` / `fallback_backend` / `held_by_backend` / `exists`、`session_exists`；`get_transcript_path` 改为不导入 |
| `.../codeagent/transcript/transcript/compat.rs` | 新增（恢复自 36165578f）：插槽注册表函数、列表合并、导入与断点续传、旧数据交接与清除 |
| `.../codeagent/transcript/mod.rs` | 模块文档补一行兼容插槽说明 |
| `.../codeagent/session/queries.rs` | 新增 `Session::session_exists` |
| `.../codeagent/session/session.rs` | `SessionApi` 转发表加 `session_exists`，模块文档同步 |
| `.../tests/integration/codeagent_transcript_compat.rs` | 找回 !579 的集成测试，补充存在性检查用例与会话层用例 |
| `.../tests/integration.rs` | 声明上述测试模块 |
| `Cargo.lock` | 契约合入后刷新到 2120e05（含 !152、!153、!154） |
| `crates/core/bootstrap-agent-kernel/src/host_adapter.rs`、`tool-runtime` 与 `execution-plans` 的两处测试 | 随锁文件带入的契约 !153 删除了 `AgentContext.inheritance_tree`，去掉 3 处 `inheritance_tree: None` 残留引用（与 !661 重叠） |

## Test Design

| 场景 | 用例 |
| --- | --- |
| 待落盘会话存在且不惊动后端与插槽 | `a_pending_session_exists_without_touching_any_backend` |
| 插槽会话经检查导入后存在，再次检查不再翻译 | `a_session_only_a_slot_holds_exists_once_it_is_imported` |
| 无人持有的会话不存在且无副作用 | `a_session_nothing_holds_does_not_exist` |
| 插槽清除旧数据后被删除的会话不再存在、不再导入 | `a_deleted_session_only_a_slot_holds_no_longer_exists` |
| 插槽不清除旧数据时删除报错且不导入；已导入会话的转录保持原样；插槽清除后转录与旧数据一起删除 | `deleting_a_session_a_slot_cannot_clear_fails_without_importing`、`deleting_an_imported_session_fails_while_the_slot_keeps_its_legacy_data`、`deleting_an_imported_session_removes_the_transcript_once_the_slot_clears_its_legacy_data` |
| 导入失败原样报错，恢复后完成导入 | `a_failed_import_is_reported_instead_of_answering_no` |
| 定位路径不触发导入 | `locating_a_transcript_path_does_not_import_from_slots` |
| 会话层：已登记存在、未登记且无人持有不存在、插槽会话导入后存在 | `session_exists_covers_registered_imported_and_unknown_sessions` |
| 会话层：关闭后只有落过盘的会话仍存在 | `a_closed_session_exists_only_if_it_was_persisted` |
| JSONL 后端真实落盘：重启后写过转录的会话仍存在，只创建未写盘的不存在且不建文件 | `a_persisted_session_exists_after_restart_on_the_jsonl_backend` |
| 插槽注册去重、撤销、同指纹幂等 | !579 原有 3 个用例 |
| 路由导入、断点续传、空翻译拒绝、列表合并、删除不导入 | !579 原有用例 |
| 契约缺省实现返回「不支持」 | CodeAgentContracts `tests/session_exists.rs`（2 个） |

验证命令：`cargo test -p codeagent-plugin-session-management`、`cargo fmt --check`、`cargo clippy`、`cargo doc`、`cargo check --workspace --all-targets --locked`（锁文件刷新后）、`python -B scripts/check_test_layout.py`、`python -B scripts/check_plugin_boundaries.py`。

契约合入前在本机用 `[patch]` 把全部 CodeAgentContracts 依赖指向本地检出（基于 Core 当时锁定的契约提交叠加 !152 的改动）做验证；合入后改为直接刷新锁文件验证。
