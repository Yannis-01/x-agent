## Why

`SessionApi::session_exists` / `TranscriptApi::session_exists` 已随 !687 落地，但**生产代码零调用者**：`session-management/src/codeagent/` 里大量会话操作仍各自用「内存注册表单点」「文件系统代理」「空结果」甚至「后端实现细节」来替代存在性判断。结果是三类可复现的问题：

- **孤儿资源**：`file_backup` 按任意 `session_id` 建备份目录+文件+DB 行；`create_transcripts` 为任意合法形状 ID 建空转录；`delete_transcript` 先置不可回滚的删除栅栏再判存在，删一个不存在的 ID 会永久封死该 ID。
- **同 ID 静默复用**：`create_session` 只查内存注册表，客户端指定的 ID 只要本进程没登记就放行，随后往既有转录末尾追加第二条 init，旧消息与旧元数据一起被沿用。
- **「不存在」被读成成功**：展示视角读空列表、历史裁剪/落盘/回顾配置的宽容默认值、`compact` 在确认存在之前就发事件并建跟踪状态、`compact_auto` 把「会话不存在」计入熔断。

接口已就绪而调用方未接入，属于「契约先行、接线缺失」。本次把 `codeagent/` 目录内的会话操作统一接到存在性检查上。

## What Changes

- **创建路径**：`Session::create` 在登记前用 `session_exists` 确认 ID 未被占用（`dispose_session_id` 指向的切换场景除外），磁盘上已有转录的 ID 一律按「已存在」拒绝，不再静默追加 init。
- **写路径闸门**：`file_backup` 的落库入口、`session_meta` 的 detached 准入（含 cwd/gitbranch/tag/title 四个写入口）在产生任何副作用之前判定会话存在；不存在的会话跳过并记日志。
- **转录层顺序**：`delete_transcript` 先判存在再置删除栅栏；`create_transcripts` 补「已登记幂等 / 未登记但存在则采纳 / 都不成立则拒绝」三分支。
- **错误语义**：`compact` 新增类型化 `SessionNotFound` 变体替代 `Engine("SessionNotFound")` 字符串哨兵；`get_cwd` / `session_data_dir` / `get_session_messages` 区分「未登记（可 open）」与「不存在」。
- **事件与状态**：`compact` 把存在性确认提到事件发布之前；`compact_auto` 只为已存在会话建跟踪条目，`SessionNotFound` 类失败不计入熔断。
- **读路径收敛**：`session/display.rs` 读到空记录后复核存在性；`session_worktree` / `session_media` 的存在性以 `session_exists` 为准，不再用「有没有 worktree 记录」「有没有会话目录」替代。

## Capabilities

### New Capabilities

- `session-exists-wiring`：`codeagent/` 目录内的会话操作以 `SessionApi::session_exists` 为唯一存在性判据；写路径先判后写，读路径区分「未登记」与「不存在」，事件与跟踪状态不先于存在性确认。

### Modified Capabilities

无。本次只接线既有接口，不新增契约方法。

## Impact

- **代码**：`crates/core/plugins/context-management/session-management/src/codeagent/` 下的 `session/`、`file_backup/`、`session_meta*/`、`transcript/`、`transcript_jsonl/`、`compact/`、`compact_auto/`、`session_worktree/`、`session_media/`。
- **行为变化**：
  - 用已存在的会话 ID 调 `create_session` 现在返回 `InvalidInput("session already registered")`，不再「续写」旧转录。切换场景（`dispose_session_id`）不受影响。
  - 删除不存在的会话返回 `NotFound`，不再返回「成功但没删任何文件」。
  - `compact` / `compact_auto` 对不存在的会话不再发事件、不再建跟踪条目、不再计入熔断。
  - `session_worktree` / `session_media` 对不存在的会话返回 404 语义，不再返回 410/400 或 200 空。
- **兼容性**：不新增契约方法，不改变 `Cargo.lock` 中的契约版本。
- **测试**：`session-management` 的 `tests/unit/**` 补存在性接线用例（创建拒绝、备份跳过、删除 NotFound、compact 不发事件、跟踪表不入表、worktree/media 判据）。
