## Context

`Transcript`（`session-management/src/codeagent/transcript/transcript.rs`）维护主候选后端、兼容插槽与选型表。当前 `TranscriptCompatibleBackend::transcript_translate` 返回 `TranslatedTranscript { working_directory, parent_session_id, entries }`，Core 在 `compat.rs::import_from_compat` 中调用后逐条重放写入主后端，并用进程内的 `incomplete_imports` 处理半成品与断点续传。

用户确认改为：兼容插件自己翻译并生成 v2 版本会话，主转录层只把它当正常会话加载；翻译接口只需要返回成功/失败。列表接口也需要支持兼容插槽发现子会话。

## Decisions

### D1 翻译只返回成功/失败，插件负责生成 v2 会话

- 契约 `TranscriptCompatibleBackend::transcript_translate(session_id)` 返回 `Result<(), TranscriptError>`。
- 成功表示插槽已经为主后端生成了可正常加载的 v2 会话（位置与格式由主后端的存储约定决定）；失败返回错误，不留下可被主后端当作完整会话加载的数据。
- 不再向 Core 返回条目、工作目录或父会话；Core 不在导入路径中写入条目。
- 删除 `TranslatedTranscript` 类型（契约仓不再有消费者）。
- 兼容插槽 `list_transcript` 保持只列主会话；新增 `list_sub_transcripts(limit)` 返回 `Vec<SubSessionSummary>`，缺省 `Ok(Vec::new())`，语义与主存储后端的同名方法一致。

### D2 Core 翻译后按正常会话重新定位与加载

- `compat.rs` 中 `translate` 只负责按注册顺序找到第一个 `is_compatible` 的插槽并调用 `transcript_translate`；返回该插槽或错误。
- `import_from_compat` 持有会话导入锁，等锁后先重新检查主后端是否已持有该会话；否则调用翻译。
- 翻译成功后用主后端的 `find_existing` 重新定位该会话：找到则登记选型并调用交接；找不到返回 `BackendError`（不登记选型、不交接）。之后的读取/列表走正常主后端路径。
- 删除 `replay`、`with_entry_envelope` 导入用法、`IMPORT_OPERATION_PREFIX`、`incomplete_imports`、`mark_import`、`import_incomplete`、`abandon_import`；删除接口不再放弃导入状态。
- 翻译失败原样返回错误，不改变选型；下一次访问会再次经过兼容插槽。

### D3 子会话列表合并兼容插槽

- `Transcript::list_sub_transcripts` 在扫描全部主候选后端后，调用兼容插槽的 `list_sub_transcripts(limit)` 并合并：
  - 以子会话 ID 去重，主后端已有的以主后端为准；多个插槽先注册者优先；
  - 合并后按 `summary.updated_at` 降序、`summary.session_id` 升序排序，再按 `limit` 截断；
  - 任一插槽扫描失败即整体失败。
- `merge_compat_session_ids` 同时并入兼容插槽的主会话与子会话 ID，保持 `list_session_ids` 对主后端与插槽口径一致。
- 会话层 `list_sessions(with_sub_session=true)` 与 `get_sub_session` 已经通过 `list_sub_transcripts` 取子会话，无需额外改动。

### D4 兼容测试夹具改为让插槽自己生成会话

- `tests/support/compat_slot.rs` 的 `FakeCompatSlot` 支持挂接一个测试用主后端作为生成目标（`InMemoryBackend` 或 JSONL `SharedJsonlStore`），翻译时通过正常后端写入路径生成 v2 会话；支持主会话与子会话登记。
- 给假插槽增加翻译失败与「返回成功但不生成会话」两种模式，覆盖错误传播与重新加载校验；旧握手/删除/交接模式保留。
- 调整既有兼容集成测试断言：翻译后由主后端正常加载，插槽旧数据在交接前保持不变；新增子会话列表合并、主后端优先、数量限制、`list_session_ids` 与翻译失败/未生成会话用例。

### D5 翻译接口传入会话数据目录与运行环境

- 契约新增 `TranscriptStoreEnvironment { config_home, session_data_dir }`：主存储后端通过 `translation_store_environment()` 提供（JSONL 返回 `config_home` 与 `{config_home}/projects`），缺省返回 `None`。
- 契约新增 `TranscriptTranslateEnvironment { config_home, app_version, platform, process_cwd }`。
- `TranscriptCompatibleBackend::transcript_translate(session_id, session_data_dir, environment)`：`session_data_dir` 为主后端的会话数据根目录，环境由 Core 结合主后端提供值与当前版本/平台/进程目录组装；主后端未提供时回退 Core 默认配置。
- 翻译过程记录 `transcript_compat_translation_started`、`transcript_compat_translation_finished`、`transcript_compat_translation_failed`（含 `session_id`、`backend_kind`、`duration_ms`、错误分类），导入完成日志同时记录导入总耗时；不记录本机绝对路径。

### D6 会话存在性前置检查与首次查询一致性

- `session_exists` 在未登记会话上同步等待 `import_from_compat`：持会话导入锁调用插槽翻译、等待翻译完成、再从主后端重新定位后才返回；并发查询在锁上等待并复用同一结果，因此首次查询不会在翻译完成前返回 `false`；若插槽返回成功但主后端定位不到会话，返回 `BackendError` 而不是 `false`。
- `Session` 新增统一前置助手：`ensure_exists`（先做存在性检查）与 `ensure_open`（存在检查后打开并恢复登记）。
- 会话级异步操作（open/get/get_sub/delete/reset/fork/list_children/export/check_cross_project_resume/消息读写/close/revert/statusline 等）先做存在性检查；需要登记会话的操作在存在但未登记时自动打开恢复。插件 HTTP/服务入口（会话 HTTP、文件历史 HTTP、会话 diff、状态线、导出、recap、建议、媒体、工作区等）同样先做存在性检查并按需打开；仅存在于兼容插槽的会话因此会在首次操作时完成翻译后正常执行。
- `Transcript::get_transcript_path` 也先走存在性检查再定位；`delete_transcript` 保留既有删除不转换语义（由 Legacy 删除路径先处理插槽持有）。

## 文件结构

| 文件 | 变更 |
| --- | --- |
| `CodeAgentContracts/crates/context-management-contracts/src/transcript/transcript/api.rs` | `transcript_translate` 返回 `Result<(), TranscriptError>`；兼容插槽新增 `list_sub_transcripts` 缺省实现；更新文档与 `TranslatedTranscript` 引用 |
| `CodeAgentContracts/crates/context-management-contracts/src/transcript/transcript/types.rs` | 删除 `TranslatedTranscript` |
| `CodeAgentContracts/crates/context-management-contracts/tests/compat_legacy_data.rs` | 更新最小插槽签名，新增子会话列表缺省为空断言 |
| `crates/core/plugins/context-management/session-management/src/codeagent/transcript/transcript.rs` | 删除导入未完成状态与重放依赖；`backend_for` / `import_from_compat` 按重新定位结果路由；`list_sub_transcripts` 合并兼容插槽；`list_session_ids` 包含兼容子会话 |
| `.../src/codeagent/transcript/transcript/compat.rs` | 简化翻译调用与 `import_from_compat`；新增 `merge_compat_sub_listings`；更新 `merge_compat_session_ids`；删除 `replay`/导入不完整逻辑 |
| `.../src/codeagent/transcript/mod.rs` 或模块文档 | 同步兼容插槽由翻译生成 v2、Core 正常加载的说明 |
| `.../tests/support/compat_slot.rs` | 假插槽支持挂接生成目标、子会话登记、翻译失败/无输出模式 |
| `.../tests/integration/codeagent_transcript_compat.rs` | 更新导入/失败/列表用例，新增兼容子会话列表与 `list_session_ids` 用例 |
| `.../tests/integration/codeagent_transcript_compat_handover.rs` | 适配插槽自产 v2 会话，保持交接、迁移与删除断言 |
| `.../session-management/Cargo.toml` | 补齐集成测试已使用的 `codeagent-plugin-session-state` dev-dependency，使测试目标可编译 |
| `.../src/codeagent/session/{queries,lifecycle,message_api,fork,session}.rs`、`session_export/export.rs`、`session_revert.rs`、`session_statusline.rs`、`session_worktree.rs` | 会话操作先做存在性检查并按需打开恢复；导出/恢复/工作树等入口补齐前置检查 |
| `.../src/plugin/codeagent/{session_view,session_http,session_http/messages,file_backup,session_diff_http,context_recap_http,context_prompt_suggestion_http,session_media_http}.rs` | HTTP/插件入口统一做会话存在性检查并按需打开恢复 |
| `.../src/codeagent/transcript_jsonl/store.rs`、`store/shared.rs` | 暴露存储环境（配置根目录与会话数据根目录） |
| `Cargo.lock` | 固定到契约 PR #175 提交 `f96077c`（含环境接口）；PR 合入默认分支后刷新到合入后的提交 |

## Test Design

| 规格场景 | 测试 | 断言要点 |
| --- | --- | --- |
| 翻译接口返回成功/失败 | 契约 `compat_legacy_data.rs` | 最小插槽实现新签名；`list_sub_transcripts` 缺省为空；交接/删除缺省仍为 `false` |
| 兼容插槽生成 v2 会话后作为正常会话加载 | `reading_a_session_only_a_compat_slot_holds_loads_it_from_the_primary_backend` | 插槽翻译后主后端能读到条目，之后追加不再翻译，插槽旧数据不变 |
| 翻译返回成功但没有生成会话 | `a_slot_that_reports_success_without_producing_a_transcript_is_rejected` | 返回 `BackendError`，不登记选型，不交接 |
| 翻译失败可重试 | `a_failed_translation_is_reported_and_can_be_retried` | 失败原样报错且不留下选型；故障解除后再次访问翻译并成功 |
| 存在性检查触发翻译后按主后端回答 | `a_session_only_a_slot_holds_exists_once_it_is_imported` | 首次检查翻译一次，之后命中主后端 |
| 子会话列表合并 | `listing_sub_sessions_merges_compat_slots_and_primary_wins` | 主后端子会话覆盖同 ID 插槽摘要；仅插槽的子会话出现；`limit` 在合并后生效 |
| 会话 ID 汇总包含兼容子会话 | `listing_session_ids_includes_sessions_held_by_slots` | 兼容主会话与子会话 ID 均出现，去重排序 |
| 会话层 `withSubSession` 列出兼容子会话 | `listing_sessions_with_sub_sessions_includes_compat_children` | 兼容插槽里的子会话出现在列表并带父会话与 `Parent` 形态 |
| 首次/并发 `session_exists` 不会提前返回 false | `session_exists_waits_for_compat_translation_and_never_answers_false_early` | 延迟翻译时两个并发查询都等待并返回 true，只翻译一次 |
| 翻译收到会话数据目录与运行环境 | `translation_receives_session_data_dir_and_environment` | `session_data_dir == {config_home}/projects`，环境含 config_home、应用版本与平台 |
| 兼容会话其他操作先检查存在并恢复登记 | `session_operations_open_a_compat_session_after_translation` | 追加消息触发翻译并打开，之后 `get_cwd`/消息视图可用 |
| 旧数据交接、迁移与删除 | `codeagent_transcript_compat_handover.rs` 现有场景 | 交接目录仍为 `<会话 ID>/compat`，旧文件随迁移/删除清理，失败保持插槽所有权 |
