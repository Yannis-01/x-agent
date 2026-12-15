# 会话转录延迟落盘：空会话不产生文件、列表不列出空会话

## 动机

`SessionApi::create_session` 现在会立即写 init 条目：`Session::create` → `write_init_entry` →
`create_transcripts` + `append_entry(init)`，磁盘上因此立刻出现
`{project_dir}/{session_id}/{session_id}.jsonl`。客户端启动、切换会话、预创建会话等场景都会
`create_session`，即使一条消息都不发，也会留下一份只有 init 条目的会话文件，并被
`list_sessions` 列出（标题回退到默认值 `(session)`）。这些文件既没有内容也不能恢复出有效历史，
只是噪声。

用户要求：

1. 会话文件的落盘后移到「第一次写入有效消息」；
2. `list_sessions` 不列没有标题（标题回退到默认值）的会话。

`create_session` 的自动写入不止 init 一条：`session-meta-cwd` 与 `session-meta-gitbranch` 在
`session-meta/create` 钩子里各写一条元数据事实（cwd 记录、git 分支），同样是追加转录。只要它们
照旧在创建时写，文件就仍然会被创建。因此本变更把这两类「记账类」写入也后移到会话真正落盘
之后。

## 变更内容

- 新增进程级登记表 `PendingInits`（`codeagent/transcript/pending.rs`）：`create_session` 只登记
  「待落盘的 init」，不碰磁盘。
- `Transcript`（`TranscriptApi` 的唯一实现）在 `append_entry` 前物化待落盘会话：建转录并先写
  init，再写本次条目。init 因此恒为首条记录，其它写入（消息、元数据）保持各自原有顺序。
- `flush` / `relocate_transcript` / `delete_transcript` / `read_events` 对「待落盘」会话给出与
  「磁盘上没有转录文件」一致的语义（不建文件、不报路由错误）。
- `session-meta-cwd`、`session-meta-gitbranch` 的创建钩子改为订阅 `message/created`（会话落盘后
  才会出现的第一个事件），自动写入不再制造空会话文件；`cd` 的 cwd 记账在待落盘会话上跳过，
  交给第一条消息补写。
- `list_sessions` 过滤掉标题回退到默认值 `(session)` 的会话。

## 不做的事

- 不改契约仓（`context-management-external-contracts`）里的 `TranscriptApi` / `TranscriptStoreBackend`
  形状，也不改数据库结构。
- 不改事件形状与 HTTP 接口形状（`session-meta/create` 钩子的订阅方是本仓内插件，改动只在本仓）。
- 不引入新的用户可见配置项：延迟落盘是会话生命周期行为，不是可选开关。
