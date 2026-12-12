# `cd` 目标目录的规范化

## Context

`cd`（`session-meta-cwd`）当前把请求里的目标目录原样当作结果：`validate_cd_target` 只做纯盘符规范化（`D:` → `D:\`）、绝对路径、存在且是目录这三项检查，之后 `set_cwd_locked` 直接把该路径用于信任判定、同目录幂等、转录迁移、`SessionApi::change_cwd`、session-meta 的 `cwd` 写入与 `session/cwd_change` 事件。

客户端（TUI）把用户输入的相对路径拼到会话当前目录后面再发请求，所以 `/cd ../` 到达服务端时是 `D:\repo\worktrees\x\..`：绝对、存在、是目录，校验通过，`..` 因此原样进入会话工作目录与全部下游记录。既有的 `same_directory` 用 `canonicalize` 比较，幂等判定不受影响——问题出在写下来的写法上，不在切没切。

### 横切约定

策略: 自主设计
参考源: `service/session-meta-cwd` 的校验入口与错误语义；`plugin-management/src/config.rs::lexical_path` 的字面消解写法；`workspace-management/src/path.rs::without_verbatim_prefix` 的前缀处理。

- 只改 `crates/core/plugins/context-management/session-management` 与 `crates/core/contracts/context-management-contracts`；不动 wire DTO、`core-openapi` 与 HTTP 状态码/错误码。
- 解析是路径运算，不引入新依赖；阻塞 IO 只在 `spawn_blocking` 里做。
- 日志不记本机绝对路径：本次不新增日志。
- 测试放在 crate 的 `tests/`：单测进 `tests/unit/codeagent/session_meta_cwd/tests.rs`。
- 生产代码不新增 `unwrap` / `expect`；数值字面量带类型后缀。

## Goals / Non-Goals

目标：`cd` 成功后，会话工作目录、session-meta 的 `cwd`、转录项目目录名、`session/cwd_change` 事件与响应里都是不含 `.` / `..` 的规范写法；`/cd ../` 真正落到父目录的规范写法上。

边界：不改写历史会话里已经写入的非规范 `cwd`；不把相对路径变成合法输入（仍按契约返回 400）；不改 `session.create` 的目录参数与 `get_create_cwd`；不做「逻辑目录 vs 真实目录」的持久化区分。

## Decisions

### 文件结构

路径缩写仅用于本表：S=`crates/core/plugins/context-management/session-management`，C=`crates/core/contracts/context-management-contracts`。

| 文件 | 职责 | 依据 | 归属任务 |
|---|---|---|---|
| S/src/codeagent/session_meta_cwd/session_meta_cwd.rs | 新增目录解析（字面消解 + 真实路径兜底 + 去掉 verbatim 前缀），`require_existing_directory` 返回解析结果；模块文档补解析语义 | D1、D2 | 1.2 |
| S/tests/unit/codeagent/session_meta_cwd/tests.rs | `..` 消解、带 `..` 的幂等目标、相对路径仍被拒 | D3 | 1.1 |
| C/src/session/session-meta-cwd/api.rs | `set_cwd` 的 `target_dir` 与返回值文档：目标解析后才落库 | D4 | 1.2 |
| C/src/session/session-meta-cwd/types.rs | `CwdChange::directory` 文档：变更后目录是解析后的规范写法 | D4 | 1.2 |

### D1. 字面消解优先，真实路径兜底

`resolve_directory` 按顺序：

1. 字面消解：去掉 `.` 与多余分隔符，遇 `..` 回退一级；已经在根（`D:\`、UNC 共享根）时 `..` 视为无操作，结果里不留 `..`。
2. 字面结果仍是现存目录 → 直接用它。
3. 否则退回真实路径：`fs::canonicalize` 解析符号链接，去掉 Windows 的 `\\?\` / `\\?\UNC\` 前缀；再失败就返回字面结果（此时 `metadata` 已确认原路径是目录，不会走到这里，兜底只为不 panic）。

理由：字面消解与 shell 的逻辑工作目录一致（`cd ../` 就是回到上一条路径的父级），也是唯一不引入跨平台改写的做法——`canonicalize` 在 macOS 会把 `/var/...` 改写成 `/private/var/...`，在 Windows 会把路径变成 `\\?\` 形式，这类改写对会话工作目录是可见的行为变化。常规路径下字面结果与真实路径相同，因此 `projects/{sanitize(cwd)}` 项目目录名不会被一个目录拆成两份。

兜底只在「字面结果不是现存目录」时生效：符号链接后接 `..` 时字面结果与真实父目录不同（例：`D:\proj\link` → `D:\shared\data`，`D:\proj\link\..` 字面是 `D:\proj`，真实父目录是 `D:\shared`）。字面结果存在时按 shell 语义用它，避免落到不存在的目录上。

### D2. 解析放在校验里，只做一次

解析与「存在且是目录」的检查在同一个 `spawn_blocking` 里完成（`fs::metadata` 一次、兜底路径再 `metadata` 一次），解析结果由 `require_existing_directory` 返回；调用方拿到的就是最终结果，不再二次规范化。相对路径在碰盘之前就被拒，解析不改变这条路径的语义。

### D3. 复制到全链路的取值

`set_cwd_locked` 里解析后的 `directory` 保持不变地用于：信任判定、`same_directory` 幂等判定、`relocate_transcript`、`change_cwd`、`record_switch`（session-meta 的 `cwd`）、`session/cwd_change` 事件、响应与 `enrich_session`。`previous_directory` 仍取会话当前值（可能是历史非规范写法），不做改写。

### D4. 契约文档

`SessionMetaCwdApi::set_cwd` 的 `target_dir` 与返回值说明补一句：目标目录在校验阶段解析成规范写法（消解 `.`/`..`，必要时解析符号链接），落库与事件里都是解析后的路径；相对路径仍按 `InvalidDirectory` 拒绝。`CwdChange::directory` 同步说明取值口径。

## Risks / Trade-offs

- [符号链接会话] 会话工作目录若以链接写法创建，`cd` 到同一真实目录后存的是链接写法的父子路径 → `same_directory` 仍用 `canonicalize` 比较，幂等判定不受影响，不会误迁移。
- [历史非规范 cwd] 不改写旧记录；再次 `cd` 到同一目录时幂等判定通过，响应给解析写法，记录在下一次真正切换时更新。
- [Windows verbatim 前缀] 只在兜底路径出现（字面结果存在时不走 `canonicalize`），处理后不会写进记录。

## Test Design

- T1 `cd_resolves_the_target_directory`：从 `from` 切到 `parent/child/..`，断言 `change.directory`、会话工作目录、session-meta 写入、迁移目标与事件目录都是 `parent`（不含 `..`）。
- T2 `cd_idempotent_target_reports_the_resolved_directory`：当前在 `to`，目标写成 `to/../to`，断言幂等成功、不 flush、不迁移、不写 meta、不发事件，响应目录是 `to`。
- T3 既有 `cd_validates_the_target_directory` 保持不动：相对路径、缺失路径与普通文件仍按 `InvalidDirectory` 拒绝、不碰转录，证明解析没有放宽校验。
