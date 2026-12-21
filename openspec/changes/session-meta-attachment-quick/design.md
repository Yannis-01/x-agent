# 设计：metadata_change 以 attachment 落盘

## 1. 基线事实

- `session-meta` 通过 `EntryInput::MetadataChanged(MetadataChangedEntry)` 追加事实；
  `codeagent/transcript/transcript.rs::entry_value` 用 `tagged_kind(EntryType::MetadataChanged)`
  序列化为 `type=system`、`subtype=metadata_changed`。
- 条目类别判别统一走 `EntryTypeExt::from_disk`（本地 `context-management-contracts`）。
- 读取侧依赖该判别的位置：`transcript_jsonl/format.rs`、`transcript/transcript.rs`、
  `transcript_jsonl/lite.rs`、`transcript_jsonl/write_init.rs` 与内存测试后端。
- 元数据事实的消费方：`session_meta/projection.rs`、`session/codec.rs::cwd_meta_change`、
  `session/lifecycle.rs` 的会话恢复扫描、`session/fork.rs` 的分叉目录解析。

## 2. 目标磁盘形态

```json
{"type":"attachment","subtype":"metadata-change/cwd","isMute":true,"sessionId":"…",
 "plugin_name":"session-meta-cwd","name":"cwd","value":"/w","deleted":false,
 "source":"set","metadata_projection_revision":1,"expected_metadata_projection_revision":null}
```

- `subtype` 固定前缀 `metadata-change/`，后缀是元数据字段名 `name`。
- 其余字段沿用原 `MetadataChangedEntry` 的蛇形字段，不搬入 metadata 对象。
- 顶层带 `isMute: true`，不写 `message` 字段；元数据 attachment 不属于会话消息视图。

## 3. 设计

### 3.1 契约层判别

- 在 `context-management-contracts` 的 `transcript_ext` 增加共享常量/辅助函数：
  `METADATA_CHANGE_SUBTYPE_PREFIX = "metadata-change/"`、`metadata_change_subtype(name)`、
  `is_metadata_change_subtype(subtype)`。
- `EntryTypeExt::from_disk`：
  - `("attachment", Some(subtype))` 且 `subtype` 带 `metadata-change/` 非空后缀 →
    `EntryType::MetadataChanged`；
  - `("system", Some("metadata_changed"))` → `None`（不兼容旧形态）；
  - 其余沿用既有映射。
- `EntryTypeExt::disk_tag` 对 `MetadataChanged` 返回 `None`（磁盘 subtype 动态携带字段名，
  写入由专门函数生成）；其它类型不变。

### 3.2 写入

- `entry_value` 的 `EntryInput::MetadataChanged` 分支改走 `metadata_change_value`：
  将 `MetadataChangedEntry` 序列化为对象，覆盖 `type="attachment"`、
  `subtype=metadata-change/{name}`、`isMute=true`。
- 外层 `with_entry_envelope` 继续补 `sessionId` 与 `version`。

### 3.3 读取

- `session_meta/projection.rs`：仅当 `type=attachment` 且 `subtype` 带 `metadata-change/` 前缀时
  投影元数据变更；字段解析保持不变。
- `session/codec.rs::cwd_meta_change`：只认 `type=attachment` + 新 subtype 前缀；旧形态返回
  `NotCwd`。
- `session/codec.rs::project_non_message`：元数据 attachment 明确归类为 `Projected::Other`，
  不尝试按普通消息反序列化。
- `session/lifecycle.rs`：cwd 元数据事实扫描不再限定 `type=system`，对所有条目调用
  `cwd_meta_change`（函数自身做类型/子类型过滤）。
- 列表计数与 select 预判随 `from_disk` 判别自动把元数据 attachment 归入 `RecordKind::Metadata`；
  `fast_count_line` 对 `attachment` 回退完整解析，避免按消息计数。
- `transcript_jsonl/format.rs::scan_line_type_prefix`：`type=attachment` 时继续扫描紧随的
  `subtype`，保证预判与完整扫描一致。

### 3.4 测试与辅助件

- 更新内存后端 `matches_entry_type`：metadata attachment 只命中 `MetadataChanged`，
  不再命中 `TranscriptMessage`。
- 更新旧夹具为 `type=attachment` / `metadata-change/<name>` / `isMute=true`；
  新增用例覆盖：写入形态、投影读回、旧形态不识别、cwd 恢复、分支/分叉复制与列表计数。
