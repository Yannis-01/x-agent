## Why

主后端（transcript-jsonl）应只承接 v2 格式的转录。当前 `Layout::find_session_agent_file` 的旧形态兜底按泛化的 `.jsonl` 后缀扫描 `{session_id}/subagents/agent-*.jsonl`，会把旧会话留下的 legacy `.jsonl` 认成该会话的主转录，读取时因格式版本不符直接报错，既没有交给兼容插槽，也无法翻译导入。

## What Changes

- 主后端所有转录识别都只认 `TRANSCRIPT_SUFFIX`（`.v2.jsonl`）：`find_session_agent_file` 的旧形态兜底同样按该后缀过滤，非 v2 的 `agent-*.jsonl` 不再被主后端认领。
- 保留旧形态 `{session_id}/subagents/agent-*.v2.jsonl` 的识别，不改变 v2 子代理会话行为。
- 新增真实 JSONL 主后端 + 兼容插槽的集成用例：项目目录存在旧 `xxx.jsonl` 与旧 `xxx/subagents/agent-*.jsonl` 时，访问 `xxx` 由兼容插槽翻译生成 v2 会话并从主后端加载，不在主后端解析失败。

## Capabilities

### New Capabilities

- `session-transcript-v2-only`：主后端只识别 v2 转录文件，旧格式文件不被误认领，由兼容插槽承接导入。

### Modified Capabilities

无。

## Impact

- **只改 CodeAgentCore，不改契约仓。** 改动集中在 session-management 的 transcript-jsonl 文件识别与对应测试。
- **行为变化：** 非 v2 命名的旧 `.jsonl` 不再被 JSONL 主后端当作自己的转录读取或采纳；原本由 v2 文件承载的会话读取、列表、迁移、删除行为不变。
- **测试：** layout 单元测试补非 v2 旧文件不命中的用例；兼容插槽集成测试补真实 JSONL 主后端上的旧文件场景。
