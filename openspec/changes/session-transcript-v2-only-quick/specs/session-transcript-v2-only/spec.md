## Purpose

规定 transcript-jsonl 主后端对转录文件的识别范围：只认 v2 命名的文件，旧格式文件不被误认领，由兼容插槽承接导入。

## ADDED Requirements

### Requirement: Primary JSONL backend recognizes only v2 transcripts

transcript-jsonl 主后端的全部转录识别（主转录、子代理转录、旧形态子代理会话兜底、会话枚举、摘要扫描）SHALL 只匹配以 `.v2.jsonl` 结尾的文件名。非 v2 的 `.jsonl` 文件 SHALL NOT 被当作主后端的会话转录定位、采纳或读取。

#### Scenario: Legacy non-v2 agent file is ignored
- **WHEN** 会话目录 `{session_id}/subagents/` 下存在旧格式 `agent-*.jsonl` 而没有对应的 `.v2.jsonl`
- **THEN** `find_session_agent_file` 不返回该文件，主后端不把该会话当作已有转录

#### Scenario: Legacy own-directory v2 agent file is still recognized
- **WHEN** 会话目录 `{session_id}/subagents/` 下存在 `agent-*.v2.jsonl`
- **THEN** `find_session_agent_file` 仍返回该文件

#### Scenario: Legacy session file hands over to compat slot
- **WHEN** 项目目录存在旧会话 `xxx.jsonl`（以及可能的旧 `xxx/subagents/agent-*.jsonl`），且兼容插槽持有会话 `xxx`
- **THEN** 访问 `xxx` 不触发主后端格式解析失败，由兼容插槽翻译生成 v2 会话，主后端按正常会话加载 `xxx.v2.jsonl`
