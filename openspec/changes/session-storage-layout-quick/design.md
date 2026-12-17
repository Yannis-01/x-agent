## Context

`bootstrap` 的默认装配（`runtime_plugins.rs::mount_context`）以 `config_home` 作为 Core 的配置根（未指定 ACP 会话根时是 `<data-dir>/.cac`，指定时为会话根下的 `.cac`），转录（`transcript-jsonl`）、会话（`session`）、媒体（`session-media`）、输入历史与 teams 都从它派生路径。`session-meta` 与 `file-backup` 是同一上下文栈里的两个 SQLite 持久化点，却各自收到 `data_dir.join(...)` 的显式路径：

| 存储 | 现状 | 插件解析规则 |
|---|---|---|
| session-meta 数据库 | `<data-dir>/session_meta.db`（`mount_context`、CLI `SessionLoader::open`） | `SessionMetaConfig::resolve_db_path`：显式 `db_path` 优先，否则 `{config_home}/session_meta.db` |
| file-backup 数据库 | `<data-dir>/file_history.db` | `FileBackupConfig::resolve_db_path`：显式 `db_path` 优先 |
| file-backup 备份目录 | `<data-dir>/file_backups/` | 显式 `backup_root` 优先 |

两个 store 打开时都会创建父目录，路径改到 `.cac/` 后全新安装无需额外建目录。

约束：

- 需求方决定不处理存量：不搬迁、不清理数据目录根下已有的旧文件。
- 日志不得写本机绝对路径。

## Goals / Non-Goals

**Goals:**

- 三个存储固定在 `<data-dir>/.cac/` 下，服务端装配与 CLI 两条入口一致。
- 全新数据目录下，数据目录根不再出现这三个文件或目录。

**Non-Goals:**

- 不搬迁、不删除、不读取旧位置已有的文件。
- 不改其他存储的位置（`workspace_management.db`、agent-kernel、`skills.json`、`tasks/` 等），也不改宿主基础设施目录。
- 不改 `session-management` 插件的解析规则、默认值与环境变量回退。
- 不提供配置项让用户指定这三个路径。
- 不改按旧路径读取这些文件的外部脚本。

## Decisions

### 路径解析：交给插件的既有规则

`session-meta` 不再传 `db_path`，`SessionMetaConfig { config_home, db_path: None }` 由插件解析为 `{config_home}/session_meta.db`，与测试夹具 `session_fixture.rs` 已在用的方式相同。`file-backup` 没有从 `config_home` 派生的规则，继续显式传入 `config_home.join("file_history.db")` 与 `config_home.join("file_backups")`。插件代码因此零改动。

### 三个存储跟随会话数据的配置根

路径取自 `config_home` 而不是 `data_dir`。宿主指定 ACP 会话根时两者不同，而 session-meta 索引的正是配置根下的会话，file-backup 的数据也按会话归属；放在同一个根下才不会把一份会话的数据再拆到两处。未指定会话根时两者相同，布局即 `<data-dir>/.cac/`。`workspace_management.db` 不在本次范围内，仍取 `data_dir`。

### 不做存量搬迁

搬迁需要处理 SQLite 边车、失败回滚和新旧位置并存等情形；需求方明确不需要，所以装配只改路径。旧位置留下的文件由文件系统原样保留，服务不再打开它们。`file-backup` 的数据无法重建，升级后旧会话的回滚历史因此不可见，这一点写进 proposal 的行为变化里。

## Test Design

期望值在写测试前锁定，均取字面量：

| 用例 | 输入 | 期望 |
|---|---|---|
| 新位置（集成测试） | 全新数据目录，根下预置内容为 `legacy` 的 `session_meta.db`、`file_history.db`；启动真实服务 | `.cac/session_meta.db` 与 `.cac/file_history.db` 存在；根下没有 `file_backups`；两个预置文件内容仍是 `legacy` |
| 恢复演练（既有测试改期望） | 真实服务写入会话标题后停止 | 能从 `<data-dir>/.cac/session_meta.db` 读到标题 |
| 文件回退（既有测试改期望） | 真实服务执行文件编辑与回退 | 备份目录位于 `<data-dir>/.cac/file_backups/<会话 ID>/` |

## 横切约定

- 生产代码不用 `unwrap`/`expect`/`panic!`；错误只经 `Result` 传播。
- 测试布局遵循 `scripts/check_test_layout.py`：集成测试入口位于 `tests/<snake_case>.rs`。
- Rust 数值字面量带类型后缀。
