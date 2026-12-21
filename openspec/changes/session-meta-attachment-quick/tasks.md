# metadata_change attachment 落盘任务

按设计见 design.md；沿用现有工作树与中文注释约定。

## 1. 契约层判别与写入

- [x] 1.1 Write tests：`context-management-contracts/tests/transcript_ext.rs` 覆盖
  `attachment + metadata-change/<name>` → `MetadataChanged`、旧 `system/metadata_changed` → `None`、
  `MetadataChanged.disk_tag()` 为 `None`。
- [x] 1.2 Implement：`transcript_ext.rs` 增加 `METADATA_CHANGE_SUBTYPE_PREFIX` /
  `metadata_change_subtype` / `is_metadata_change_subtype`，更新 `EntryTypeExt::from_disk` 与
  `disk_tag`；`transcript/transcript.rs::entry_value` 的 `MetadataChanged` 分支改产出
  `type=attachment`、`subtype=metadata-change/<name>`、`isMute=true` 的 JSON。

## 2. 读取与投影

- [x] 2.1 Write tests：投影、cwd 恢复、生命周期/转录格式扫描相关用例更新为新形态，并补旧形态忽略。
- [x] 2.2 Implement：`session_meta/projection.rs`、`session/codec.rs`、`session/lifecycle.rs`、
  `transcript_jsonl/format.rs`（scan_line_type_prefix `attachment` 扫描 subtype）、
  `transcript_jsonl/lite.rs`（attachment 回退完整计数）与测试后端 `in_memory_backend.rs` 适配。

## 3. 夹具与验证

- [x] 3.1 Update：替换测试中旧 `system/metadata_changed` 夹具与断言为 attachment 形态。
- [x] 3.2 Verify：`openspec validate session-meta-attachment-quick --strict`、
  `cargo fmt --check`、`cargo clippy -p codeagent-plugin-session-management -p context-management-contracts --all-targets`、
  `cargo test -p context-management-contracts -p codeagent-plugin-session-management`、
  `python -B scripts/check_plugin_boundaries.py`、`python -B scripts/check_test_layout.py`。
