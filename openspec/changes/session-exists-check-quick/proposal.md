## Why

转录层和会话层都没有「这个会话是否存在」的判定接口。调用方只能间接推断：`read_events` 在单后端下对不存在的会话返回空列表，与「存在但没有可回放条目」无法区分；`get_transcript_path` 的 `Ok(Some)` 只说明将来会落在哪；`list_session_ids` 是全量目录扫描。外部宿主在转发消息、恢复会话前需要一次明确的、不带副作用的判定。

同时，只存在于兼容插槽（历史格式或旧存储）里的会话，当前完全接不进来：契约里的 `register_compat_store` 在 Core 侧随 29e2005e9（!593）被整体回退，`Transcript` 一直走契约的缺省实现，一律拒绝注册。本变更恢复 !579 的插槽行为，并让存在性检查成为插槽会话的显式入口：主后端不持有、插槽能承接时，先完成翻译与导入，再回答「存在」。

## What Changes

- **契约新增两个带缺省实现的方法**（CodeAgentContracts !152，Core 刷新锁文件后使用）：`TranscriptApi::session_exists` 与 `SessionApi::session_exists`。契约只声明接口，缺省实现一律返回「不支持」，判定逻辑全部在 Core 实现。
- **转录层存在性检查**：待落盘的会话存在；主后端持有的会话存在；主后端都不持有时，由第一个能承接的兼容插槽翻译并导入首个候选后端，导入完成即存在；其余回答不存在。导入、翻译或 I/O 失败原样报错，不以「不存在」掩盖。
- **完整恢复兼容插槽**（对应 36165578f / !579）：`register_compat_store` / `unregister_compat_store` 的注册表（同类去重、同配置指纹幂等重注册）；每个会话级接口执行前先看主后端是否持有该会话，没有就由插槽翻译并导入主后端；列表取主后端与插槽的并集，同一会话以主后端为准；`list_session_ids` 汇总插槽会话；删除不触发导入；导入条目带固定幂等键，中途失败按「导入未完成」处理，下次访问从断点续传。
- **导入后交接旧数据**（契约 CodeAgentContracts !160：`TranscriptCompatibleBackend::handover_transcript`，缺省返回「不搬运」）：导入成功后，转录层让插槽把该会话的旧文件搬进会话数据目录下的 `compat` 子目录（主后端能给出转录文件位置时，即文件所在项目目录下的 `<会话 ID>/compat`）。交接后插槽不再持有该会话，旧文件随 `cd` 的会话目录迁移一起搬走、随删除一起清理，不再依赖进程内的「已删除」标记；不搬运或搬运失败的插槽保持列表合并与删除隐藏。
- **删除时让插槽清掉旧数据**（同一契约 PR !160：`TranscriptCompatibleBackend::delete_transcript`，缺省返回「未清除」）：会话被删除而插槽仍持有它时（从未导入，或插槽不搬运），转录层先调用插槽清除旧数据，再删除主后端上的转录，不经过翻译与导入；插槽不清除或清除失败时删除报错，两边的数据都保持原样，不设进程内的「已删除」标记。
- **定位不导入**：`get_transcript_path` 只在主后端已持有会话时定位，不触发插槽导入，符合契约「只做定位」的约定。
- **会话层存在性检查**：进程内登记的会话（含禁用持久化的会话）直接存在；未登记的会话交给转录端口判定。

## Capabilities

### New Capabilities

- `session-exists-check`：转录端口与会话端口提供存在性检查；兼容插槽恢复为可注册、可路由导入、可并入列表，并成为存在性检查的转换入口。
- `compat-handover`：兼容插槽导入成功后把旧数据交接进会话数据目录，之后随会话目录一起迁移与清理；会话删除而插槽仍持有时由插槽清掉旧数据。

### Modified Capabilities

无已发布的 openspec/specs 条目。

## Impact

- **契约仓**：新增两个带缺省实现的 trait 方法，缺省返回「不支持」，见 CodeAgentContracts !152；插槽新增 `handover_transcript` 与 `delete_transcript`，缺省分别返回「不搬运」与「未清除」，见 CodeAgentContracts !160；Core 在两者合入默认分支后刷新 `Cargo.lock`（最终指向 77b3760）。
- **代码**：`context-management` 的 session-management 插件。`transcript.rs` 恢复兼容插槽接线并新增存在性检查，新增 `transcript/compat.rs`；`session/queries.rs` 新增会话层判定，`session.rs` 的转发表加一行。不涉及其他业务域。
- **行为变化**：未注册兼容插槽时，路由、列表、删除的行为与变更前一致；注册插槽后，只在插槽里的会话在被读取、排空、迁移、派生或检查存在性时导入主后端，列表会多出这些会话。
- **已知限制**（沿袭 !579）：「导入未完成」标记只在进程内有效，进程在导入中途崩溃时半成品会被当成完整转录。主后端定位不到转录文件（如 SQLite）时没有交接目录，不调用交接。
- **测试**：找回 !579 的集成测试 `codeagent_transcript_compat.rs` 并补充存在性检查用例（转录层 6 个、会话层 3 个）与删除后不再存在的回归用例；`codeagent_transcript_compat_handover.rs` 覆盖旧数据交接的 4 个场景（假插槽在 `tests/support/compat_slot.rs`）；删除时清除旧数据的场景（插槽清除后不残留、插槽不清除时删除报错且不导入、清除失败原样报错、已导入会话在插槽清除前后分别报错与一并删除）；契约仓的 `session_exists.rs`、`compat_legacy_data.rs` 验证缺省实现返回「不支持」「不搬运」「未清除」。
