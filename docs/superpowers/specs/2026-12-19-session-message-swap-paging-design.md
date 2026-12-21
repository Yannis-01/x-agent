# 会话消息 swap 分页存储与增量重放设计

- 日期：2026-12-19
- 范围：`crates/core/plugins/context-management/session-management`（会话层与 transcript-jsonl 内部实现）
- 相关 PR：!736（优化提交将被本设计替换实现；外部 contracts API 不变）

## 1. 背景

当前会话打开路径把整份 JSONL 转录解析为 `Value` / `EntryRecord` 列表并全量重放，随后在内存中保留 `MessageLog`（视图 + 操作历史各持一份消息引用）并在 `/message` 处克隆完整消息视图、构造完整响应 `Vec<u8>`。实测（真实二进制、HTTP GET `/message`）：

- dev 100MiB：cold 41.6s / warm 14.0s 峰值 RSS 2.44GB；优化后仍为 cold 3.73s / warm 0.97s 峰值 RSS 1.01GB
- dev 1GiB：cold 178s / warm 23.6s 峰值 RSS 12.45GB；优化后 cold 71.2s / warm 24.4s 峰值 RSS 9.18GB
- release 1GiB：cold 32.1s / warm 13.1s 峰值 RSS 9.13GB / 5.81GB

问题不是单点热循环，而是内存模型：

1. 消息正文在内存中可能同时存在于视图、操作历史、查询结果、响应缓冲中；
2. 被 replace/delete/rewind 移出视图的 dead 消息继续驻留在操作历史中；
3. 每次 `/message` 克隆整份消息视图并构造完整响应缓冲；
4. 单进程内虽然已有增量更新，但打开会话时仍保留整份记录数组，且 hook 的 `get_session` 会触发二次全文件摘要扫描；重启后的冷启动全量重放是允许的，但内存必须是流式的。

## 2. 目标与约束

### 2.1 必须满足

1. **冷启动允许全量重放**：不新增 sidecar checkpoint/index 文件；JSONL 是唯一原始事件存储。冷启动重放必须单次流式扫描，按 batch 处理，不得在内存保留整份 `Vec<EntryRecord>`/`Value` 树，不得二次全文件扫描。
2. **单进程内必须增量重放**：追加消息和 replace/insert/delete/rewind/compact 操作只增量更新视图槽位、op 历史与分页存储；同一进程内任何查询、写入、`/message`、`get_session`、hook 回调路径都不得触发全量重放。
3. **用 mmap 分段文件换出**：使用 `memmap2 = "0.9"` 将固定大小 swap 段文件映射进地址空间，按每会话 32MiB 预算缓存映射并淘汰取消映射；不在当前视图中的消息段取消映射，后续 revert/replace/history/view_at 需要时重新映射加载，不再回读 JSONL。JSONL 只在冷启动重放时读取。
4. **内存中消息正文只有一份**：视图和操作历史只存槽位引用；消息正文只存在于分段文件的一份编码字节中（活跃段在内存构建，封存后按预算 mmap 缓存）。只有请求处理/模型请求期间允许临时解码出 `Message` 副本，处理后立即释放。
5. **外部契约不变**：不修改 CodeAgentContracts 公开 API；复用已合入的流式读取契约，其余内部接口放在 Core 内部模块。

### 2.2 非目标

- 不改变 JSONL 落盘格式、事件语义、会话视图/重放语义、`/message` 响应 JSON 结构和字段。
- 不改变 compact/context 等上层业务算法。
- 不做跨进程持久化索引或提前解析缓存。
- 不把模型请求的 `Vec<Message>` 也纳入分页；模型请求是唯一允许整体物化消息列表的场景（瞬时副本），请求结束即释放。

## 3. mmap 分段选型结论

选型结论：swap 文件是可再生缓存，采用自管固定大小段文件（默认 8MiB/段）+ `memmap2` 映射缓存，不引入 swap-pool 的实体/工作线程模型：

- swap-pool 类型不是 `Send/Sync`，需要独立工作线程与通道串行化封页/加载；
- `entity.value()` 总是克隆实体值，冷页读取必须绕开库内部文件布局直读文件，耦合脆弱；
- 每个实体一个 swap 文件，1GiB 会话会产生数百个文件；同步 `fs::write` 封页，无 mmap 零拷贝；
- swap 文件是可再生缓存，不需要持久化语义，库的实体/所有权模型收益低。

因此采用**固定大小段文件 + `memmap2` 映射缓存**：

- 段内包含若干条二进制编码消息；默认段大小 **8MiB**（上限，按整条消息追加，不拆消息；单条消息超过段大小时独占一段）；
- 默认每会话 mmap 缓存预算 **32MiB**（可配置）；封存段按预算 LRU 淘汰并取消映射；
- 每个 `MessageStore` 独占会话基目录下的实例子目录，最后一个引用释放时清理；
- 1GiB 会话约 1000 个页实体/swap 文件；
- 页内消息布局：连续记录 `[u32 body_len][rmp-serde 序列化的 MessagePack 字节]`（直接按类型编码/解码；`bincode` 不支持契约消息中的 `serde_json::Value`/untagged 形状，故使用自描述二进制 MessagePack），槽位记录 `(segment_id, offset, len)`；
- 活动段使用内存构建缓冲，达到段大小或强制换出时顺序写为 swap 段文件；已封存段不可变；活动段内存最大不超过一段 + 单条超大消息；
- 页首次访问（`value()` 临时克隆字节并解码）后由 pool 的 LRU 管理热页；显式 `value_unallocate()`/flush 用于换出只含 dead 槽位的页；热页字节在 pool RAM 中，冷页在 swap 文件，不存在第三份常驻消息数据。

## 4. 数据模型

### 4.1 槽位（Slot）

消息正文的稳定引用，不使用消息对象指针：

```text
PageRef { page: u32, offset: u32, len: u32 }
SlotMeta {
    page_ref: PageRef,
    uuid_hash: u64,
    message_id_hash: u64,
    flags: u16,        // is_persist / is_mute / 是否有 tool_use / 是否有 tool_result 等
    kind: u8,          // 普通消息 / 内联 op 消息 / pinned init 等，按实际需要
}
```

- 槽位只在冷启动重放、追加消息、op 内联消息插入时分配；槽位号在会话生命周期内稳定。
- 槽位表只存元数据，不存消息正文、不存完整 uuid/message_id 字符串。
- uuid 锚点查找使用哈希索引（哈希 → 槽位候选）；命中后加载候选消息（或页）校验精确 uuid，哈希碰撞时走精确回退；重复 uuid 判定同样以校验后的结果为准，保持现有重放语义。
- 消息 id 分组使用槽位元数据上的 `message_id_hash` 与视图分组索引；碰撞时加载校验。

### 4.2 内存中的单一副本不变量

任一时刻，每条消息正文只可能处于以下状态之一：

- 位于活动页构建缓冲中的一份编码字节；
- 位于分段文件中的一份编码字节（活跃段：构建缓冲；封存段：文件 + 预算内 mmap 缓存）；按 store 实例独占目录，关闭/删除后由最后一个引用释放时清理；
- 请求处理期间临时存在：`entity.value()` 返回的字节副本 + 解码出的 `Message`；请求/消息分组处理结束后立即释放，绝不回写到视图或操作历史。

禁止：

- 视图或 op 历史保存 `Arc<Message>`/`Message`/`Vec<Message>`；
- `/message` 为整份视图建立 `Vec<Message>` 或整份响应 `Vec<u8>`；
- 任何路径长期缓存解码后的 `Message` 列表。

### 4.3 视图与操作历史

- 当前视图：`Vec<SlotId>`（或等价紧凑数组）。
- `view_at(revision)` 所需的历史：`Vec<ViewOp>`，每个 op 只保存类型、修订号、范围/锚点槽位、内联消息槽位、`keep` 等元数据，**不保存消息内容**。
- `ViewOp`：
  - `Append { slots: SmallRange<SlotId> }` /等价紧凑表示：内容消息追加只记录槽位；
  - `Replace { start, end, with_slots }`、`Insert { at, slots }`、`Delete { start, end }`、`Rewind { keep }`。
- `history_view`（保留死分支的历史视图，用于导出/fork 等）：基于槽位元数据记录内容槽位的文件顺序与 op 内联槽位，不复制消息正文；导出时逐槽位加载/流式写出。
- 视图被移出的槽位不释放槽位元数据（历史修订和 op 历史仍可引用），但所在页按换出策略变冷。

## 5. 冷启动全量重放

冷启动入口仍为 `open`，但实现改为单次流式重放：

1. 从 transcript-jsonl 以流式 batch 读取条目（复用已合入的流式读取契约；batch 大小有界，例如 256 条或按字节上限）。
2. 对每个 batch 中的记录：
   - init / 元数据 / cwd 事实：直接提取需要的会话元信息，不保留记录；
   - 普通消息：`fast_project` 投影为 `Message` 后立即 MessagePack 序列化进入分页存储并分配槽位；不保存 `Message` 到视图/历史；
   - op：解析 op 规格并立即应用到视图槽位与 `ViewOp` 历史；op 内联消息同样编码进页并分配槽位；`with` 原文不驻留；
   - 处理完 batch 释放所有 `Value`/`EntryRecord`。
3. 重放结束后得到视图槽位、槽位表、op 历史和分页存储；冷启动阶段允许读到 dead 消息，但 dead 消息只以分页字节存在，不保留 `Message`。
4. 冷启动期间同步计算会话摘要所需信息（消息数、文件大小、创建/更新时间等）；已登记会话的 `get_session` / state-restored hook 直接使用会话摘要，不再触发 `list_transcripts` 对整份转录的二次摘要扫描。`first_prompt` 仅按现有 head 窗口（最多 64KiB）按需读取。
5. 冷启动不写 sidecar；swap 文件只是临时内存页缓存，进程重启直接丢弃并重建。

性能要求：冷启动不得把全部记录放进一个 `Vec`；单批内存有界；避免第二次全文件扫描。

## 6. 单进程增量路径

### 6.1 写入与视图操作

- 追加消息：先按现有流程持久化到 JSONL；成功后编码入活动页、分配槽位、追加到视图槽位末尾并记录 `Append` op；不重跑历史。
- replace / insert / delete / rewind / compact：
  - 视图规划使用槽位元数据定位范围/锚点（需要精确 uuid/MessageId 时只加载匹配候选槽位的消息校验，不物化整份视图）；
  - 先持久化 op 条目；成功后增量修改视图槽位列表与 `ViewOp`；
  - op 内联消息立即编码分页并分配槽位，作为 `with_slots`/`slots` 记录；消息正文只在分页存储中存在一份；
  - 移出视图的槽位标记为 dead；若其所在页不再含 live 槽位，显式换出该页到 swap 文件；
  - 写入失败时视图/槽位/分页变更按现有事务纪律回滚，不留下不一致引用。
- `MessageLog` 被槽位视图 + `ViewOp` 替换；旧 `Op` 中保存消息内容的历史全部移除。

### 6.2 查询与读取路径

- `messages()` / `get_session_messages`：按当前视图槽位临时解码为 `Vec<Message>` 返回（这是外部契约要求的瞬时列表，调用方释放后不缓存）。这是唯一会整体物化消息列表的通用入口，也是模型请求使用的入口。
- `view_at(revision)`：只重放 `ViewOp` 槽位历史，再按请求快照解码所需槽位；不读 JSONL。
- 历史导出 / fork：按槽位顺序流式读取/写出，避免把整个历史视图同时物化。
- `get_session`、title/meta 查询、hook 回调、search 等路径不触发全量重放；已登记会话的摘要来自会话内存摘要。
- 单进程内任何路径不允许再调用全量 `replay` 或读取整份 JSONL。

## 7. `/message` 流式响应

- handler 仅快照当前视图的槽位引用（`Arc<[SlotId]>` 或等价增量快照），不克隆消息正文；写锁不跨整个响应流持有。
- 响应体使用固定大小 chunk（例如 64KiB）的流式 HTTP body，由后台任务顺序生成；生成逻辑：
  1. 按视图槽位顺序遍历；消息 id 合并按现有语义进行（同 `info.id` 合并，`info` 取最后写入条目，`created` 取最早条目），id 分组/碰撞校验走槽位元数据索引；
  2. 父消息 `parentID` 用流式游标维护 `last_user_side`，不构造全量 `assistant_parents` map；
  3. 工具结果关系：先扫描视图槽位中带 tool_result 标记的槽位（仅加载这些消息），临时构造 `tool_use_id → 结果` 映射；不为所有消息构造副本；
  4. 每条消息从对应页解码（临时），直接写入 JSON chunk；处理完即释放；不创建整份 `Vec<Message>`，不创建整份响应 `Vec<u8>`；
  5. 保持 mute 过滤、system/boundary 跳过、附件校验、compact 摘要前缀剥离、文本/推理/工具 state/pending/error/completed 等输出字段与现有实现完全一致。
- 页加载/解码和分页写入涉及同步文件 IO 时在阻塞线程池执行，避免阻塞异步运行时；流式响应期间内存上界 = 会话索引 + mmap 缓存预算 + 活跃段 + 输出 chunk + 单条超大消息临时副本。

## 8. swap 页生命周期与并发/错误处理

### 8.1 目录与清理

- 每会话 swap 目录放在会话数据目录下（例如 `data/swap/<session_id>/`，实现时对齐现有布局），由会话创建/删除/归档/迁移/关闭流程管理；必须随会话删除一起清理，进程启动时清理孤立 swap 目录。
- swap 段文件由 store 独占实例目录管理，最后一个引用释放时清理；关闭/删除只移除空会话基目录，不误删活跃流仍持有的页文件。
- swap 只是内存优化缓存，不承载数据持久性；磁盘满或 IO 失败不得导致消息数据丢失或视图语义变化：
  - 热页/活动页换出失败时保留在内存并记录告警，后续重试；
  - 解码/加载失败按现有消息读取错误语义处理，不能静默丢消息；
  - 冷启动重建不受旧 swap 文件影响。

### 8.2 并发

- 每个会话的槽位视图、槽位表、分页存储由一个会话级锁保护；写入/op 在锁内做规划与提交，持久化期间遵守现有锁顺序。
- `/message` 流式生成持有视图槽位快照和池句柄，不长期持有会话写锁；并发写入不会破坏正在输出的快照；快照只复制槽位引用（元数据），不复制消息正文。
- 封存段顺序写入固定大小文件；读取通过 `Mmap` 切片直接解码并按预算 LRU unmap，写盘失败退化为内存段。
- 段映射缓存由 store 统一管理（预算内 LRU）；请求/流式渲染期间只保留瞬时解码 `Message`，不再复制整页字节。

## 9. 验收指标

在真实 `codeagent` 二进制、隔离数据目录、HTTP GET `/api/v2/session/{id}/message` 的压测口径下（同一测试脚本和 100MiB / 1GiB 合成现代 JSONL）：

| 指标 | 目标 |
|---|---|
| 100MiB 会话常驻/热路径峰值 RSS | ≤ 150MiB |
| 1GiB 会话常驻/热路径峰值 RSS | ≤ 300MiB（不含临时组装模型请求） |
| 1GiB 冷启动加载（建立索引/视图/分页，不含 `/message` 响应输出） | release 构建 ≤ 5s |
| 1GiB 热 `/message` | TTFB ≤ 200ms；总时长受 1.35GiB 响应输出限制，目标 single-digit 秒；流式期间内存峰值有界、不随响应大小增长 |
| 单进程内重放次数 | 冷启动 1 次；同一进程任何其他路径 0 次全量重放 |
| swap 文件数量 | 与页数同阶（1GiB 约 1000–4000 个），不是与消息数同阶 |
| 正确性 | 现有全部会话/转录行为、`/message` 响应结构与黑盒用例保持一致 |

指标测量同时记录 dev 与 release 构建；若默认分页/预算参数导致指标不达，调整默认参数（页大小、RAM 预算、batch 大小）后重新验收，不降低语义正确性。

## 10. 测试策略

### 10.1 单元测试

- 分页存储：消息二进制编码/解码、跨页边界、超大单条消息独占页、页内偏移定位、活动页封页、LRU 热/冷切换、显式换出/重新加载。
- 单副本不变量：槽位/视图/op 历史不持有消息正文的可测试约束（例如槽位表结构测试、测试中统计解码次数/强引用）；`value()` 临时副本使用后释放。
- 语义对等：以现有 `MessageLog`/重放实现为参考，对 append/replace/insert/delete/rewind/compact/legacy 边界/重复 uuid/锚点缺失/keep_pre_compact/keep_dead_branches 做随机或表驱动对等测试；`/message` 输出在不同消息类型、同 id 合并、工具结果、附件、mute 下与旧实现字段等价。
- 增量重放：同进程追加/操作后不触发全量重放（用可注入的 replay 计数/测试钩子断言）；`view_at` 只重放 ViewOp 元数据。
- IO 失败/降级：模拟 swap 写入失败、页损坏、swap 目录清理、磁盘满时保留内存并继续正确读取。
- 冷启动流式：batch 处理后不保留整份记录（可用大 fixture + 峰值/分配断言辅助），损坏行/旧格式/分支指针/无换行尾行保持现有语义。

### 10.2 集成与插件测试

- `session-management` 现有 unit/integration/plugin 套件全部通过（除已记录的既有环境性失败）。
- `/message` HTTP 测试补充 chunk 边界、大响应流式输出、`/message` 与模型视图/展示视角（pre-compact）一致性。
- `get_session` / hook state-restored 不触发额外全文件摘要扫描的测试。
- 并发测试：/message 流式读取期间并发 append/op，视图一致性与 swap 页访问无死锁。
- 生命周期测试：fork/export/delete/archive/relocate/关闭后 swap 目录清理，启动清理孤立目录。

### 10.3 压测与黑盒

- 更新临时 `tmp/scale/probe.py` 验证 100MiB/1GiB dev/release 的 cold/warm TTFB/总时长/峰值 RSS/swap 文件数。
- 运行真实二进制 + 本地 mock 的黑盒验证脚本，覆盖替换、压缩、导出、fork、大转录和重启一致性。
- 提交前运行 `cargo fmt`、`cargo clippy`、`cargo doc` 与常规测试；结果写入 PR 描述。

## 11. 实施边界与顺序建议

1. 在 `session-management` 内引入 `memmap2` 与 `rmp-serde`（MessagePack 编码，不引入 contracts 变更）。
2. 实现分页消息存储 + 槽位表 + 视图/Op 历史，并用参考实现对等测试锁住语义。
3. 接入冷启动流式重放（单次 batch 扫描）与同进程增量写入/操作。
4. 将 `/message` 改为槽位流式渲染；移除 `MessageLog` 中消息副本路径。
5. 清理重复扫描（`get_session`/hook 摘要、旧全量入口）并补齐生命周期清理。
6. 运行全套测试、黑盒和 100MiB/1GiB dev/release 压测；验收达标后将实现 squash 到同一提交并更新 PR !736。

注意：本设计文档单独提交；实现阶段会按单一 MR 单 commit 规则整理到 PR !736。
