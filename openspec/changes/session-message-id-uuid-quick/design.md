## Context

`session` 插件的消息视图由 `MessageLog` 维护，`Message` 的 `id` 是 `MessageId(String)`，来自外部契约仓 `context-management-external-contracts`（本仓只读）。当前只有两处生成 `msg-{n}`：

| 位置 | 触发条件 | 现状 |
|---|---|---|
| `codeagent/session/message_api.rs::Session::complete` | 追加/替换/插入时调用方没给 `id` | `msg-{写入前视图长度 + 序号}`，跳过视图里已有的标识 |
| `codeagent/session/lifecycle.rs::Session::restored_entry` | 恢复时记录里 `message.id` 为空 | 按消息记录序号补 `msg-{序号}` |
| `codeagent/session/lifecycle.rs::restore` | 同上（`Restored.messages` 的投影） | 按视图长度补 `msg-{n}`；该方法的消息副本当前只用于长度，但代码与文档都写明了编号口径 |

需要补标识的记录有两类：

1. **旧转录**：消息条目落盘时没有消息标识（本插件引入标识之前的转录、外部写入的转录）；
2. **附件/扩展条目**：当前 `codec.rs::message_entry` 会把消息标识写成顶层 `messageId`，恢复时直接沿用；只有没有 `messageId` 的历史条目才落到补全分支（`provider_from_disk` 显式留空）。

标识是视图里的定位键：`MessageLog::position`/`last_position`、`SessionApi` 的替换/插入/删除/回退锚点、会话检查点（`session_revert`）、文件备份效果（`file_backup`）都按它查找消息。因此恢复补全必须**稳定**：同一份转录每次恢复都要得到同一个标识，否则恢复后新写入的检查点/回滚点会在下一次恢复时失配。

### 横切约定

- 标识是不透明字符串，调用方可以自己给 `id`（例如模型回复 ID）；本次只改**系统分配**的那一部分。
- 版本位与变体位统一由 `ids.rs` 固定（与默认会话 ID `generate_session_id` 同源），不散落到各调用点。
- 注释与文档使用中文；不改外部契约仓，不改传输字段。

## Goals / Non-Goals

**Goals**

- 新写入的会话消息在没有 `id` 时分配 UUID v4（版本 4、变体 RFC 4122），不再出现 `msg-{n}`。
- 恢复时为缺少 `id` 的记录补上**确定性**的 UUID v4：同一会话同一位置每次恢复都相同。
- 恢复补全与写入补全共用同一套 UUID v4 形状定义，注释同步更新。

**Non-Goals**

- 不改 `MessageId` 的契约形态（仍是 `String` 包装），不改 HTTP/SSE 字段。
- 不改模型回复 ID（`agent-runtime` 的 `msg_<毫秒>_<序号>` 回退）与团队邮箱标识（`msg-<seq>-<uuid>`）。
- 不改附件/扩展条目的磁盘形态：标识随顶层 `messageId` 落盘是既有行为，本次只改「缺失时才补」的生成口径。
- 不改变「同一批消息里调用方显式给出的 `id` 原样保留」的行为。

## Decisions

### 新写入：注入随机源的 UUID v4

`ids.rs` 抽出统一的 UUID v4 文本生成：

```rust
/// 消息标识：UUID v4 文本；版本位与变体位由本函数固定。
pub fn generate_message_id(random: u128) -> MessageId;
```

实现与 `generate_session_id` 共用 `Builder::from_u128(random).set_version(Version::Random).set_variant(Variant::RFC4122)`，随机数取自 `Session` 注入的随机源（`SessionInner::random`），因此测试里用递增计数器就能得到可预期的标识。

`Session::complete` 改为：`id` 为空 → `MessageId(generate_message_id((self.inner.random)()))`。原来的「跳过视图已有标识」的循环随之删除：随机 UUID v4 的碰撞概率可以忽略，不再需要位置枚举；`complete` 也不再需要 `view` 参数（三个调用点同步去掉）。

### 恢复补全：确定性 UUID v4

恢复补全不能取随机数，否则同一份转录每恢复一次标识就变一次，历史检查点/回滚点/文件备份效果会失配（见 Context 的「稳定」要求）。因此按「会话 ID + 消息记录序号」派生：

```rust
/// 无 `id` 的历史消息的兜底标识：由会话 ID 与视图位置派生的 UUID v4 文本。
pub fn legacy_message_id(session_id: &SessionId, index: usize) -> MessageId;
```

- 输入：`SHA-256("codeagent.message-id.v1\0" + session_id + "\0" + index)` 的前 16 字节；
- 输出：同样固定版本 4 与 RFC 4122 变体位，形状与随机 UUID v4 完全一致；
- 稳定性：同一会话的同一记录序号恒定，恢复幂等；
- 唯一性：同一会话内序号不同 → 摘要不同；不同会话前缀不同 → 不会跨会话串号。

`restored_entry` 与 `restore` 都改用该函数；`restore` 因此需要 `session_id` 参数（调用点 `Session::open` 已有）。两处文档里的 `msg-{n}` 口径同步改写。

### 为什么不直接把条目 `uuid` 当消息标识

附件条目的 `uuid` 由转录层分配（v4），但外部/旧转录的 `uuid` 可以是任意字符串（`u1`、`a1`），直接复用会把非 UUID 形状带进消息标识，且没有序号兜底时多行会重号。派生方案对任意 `uuid` 都成立。

## Test Design

| 场景 | 输入及字面量期望 | 测试 |
|---|---|---|
| 追加分配 UUID v4 | 空 `id` 追加一条；视图 `id` 可被 `Uuid::parse_str` 解析、版本 4、变体 RFC 4122；`uuid` 与回执一致 | `append_assigns_ids_and_uuids_and_persists` |
| 显式标识原样保留 | 先以显式 `id="msg-2"` 追加，再追加空 `id` 两条；显式值不变，其余为 UUID v4 且互不相同 | `empty_ids_are_replaced_with_fresh_uuids` |
| 恢复补全形状 | 没有 `id` 的旧条目（`type=user` 无信封字段）恢复后 `id` 为 UUID v4 | `open_session_projects_foreign_entries_without_envelope` |
| 恢复补全幂等 | 同一会话 `close` 后再 `open`，同一条记录的 `id` 不变 | 新增 `restore_fills_missing_ids_with_stable_uuids` |
| 附件条目恢复 | `type=attachment` 条目恢复后 `id` 为 UUID v4 且与同会话其它消息不同 | `open_session_projects_an_attachment_entry_without_envelope` |
| 附件标识跨重启 | 黑盒：附件以空标识写入后按 UUID v4 落盘到 `messageId`，重启恢复后标识不变，以它作分叉锚点仍命中 | `an_attachment_keeps_its_message_id_across_a_restart` |

## Validation

1. 先改测试并确认 RED（现状返回 `msg-1`、`msg-2`，UUID 解析失败）。
2. 实施后跑 `cargo fmt --check`、`cargo check --workspace --all-targets --locked`、`cargo clippy -p codeagent-plugin-session-management --all-targets --locked -- -D warnings`（确认无新增）、`cargo test -p codeagent-plugin-session-management`、`python -B scripts/check_test_layout.py`。
3. 运行记录与临时产物只落忽略的 `target/`。
