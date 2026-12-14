## Context

现有分支已经挂载真实的 Cordis 文件插件，保留本地路径、目标锁和按目录句柄发布的实现。设计仓第 10 篇规定首版仅含五个本地接口，Rust 层收口与端到端验证作为一个 phase 实施。

### 横切约定

策略: 自主设计
参考源: 设计仓《详细设计-内核-基础设施-10-文件系统能力》§3.1.6.1、§3.1.6.3–§3.1.6.10

- 复用 Cordis `v0.2.0` 的类型化 Service、代次与清理回调。平台文件 I/O 经 Core 使用的 Tokio 阻塞池执行。
- 条件写入的冲突码使用 `AlreadyExists` 或 `StaleVersion`。同目标的版本校验、暂存和发布共用目标锁。
- 保持默认配置序列化身份。移除的配置键按未知字段拒绝。
- 保留有效的本地读取、版本竞争、目标锁和路径测试，删除随行为一起移除的测试。

### 知识路由

tags: [async]
routed_skills: [rust-async]

## Goals / Non-Goals

**Goals**

- 用五个本地原语完成真实 Cordis 发布、调用与退役。

**Non-Goals**

- 命令沙箱联动和面向模型的文件工具另立变更。

## Decisions

### 进程内架构

```mermaid
flowchart TB
    subgraph Core["codeagent-core 进程"]
        Boot["Core bootstrap<br/>读取 fs.cwd 和 fs.max_text_bytes"]
        Cordis["Cordis Runtime"]
        Plugin["FileSystemPlugin<br/>校验配置、装配本地后端"]
        Caller["可信 Core 调用方"]
        Service["codeagent.fs<br/>FileSystemService"]
        Local["本地后端 ManagedFileSystem<br/>路径解析、有界读取、目标锁、原子写入"]
        Obs["Tracing / OpenTelemetry"]

        Boot -.->|挂载和卸载| Cordis
        Cordis -.->|驱动插件生命周期| Plugin
        Plugin -.->|注册类型化服务| Service
        Caller -->|通过服务句柄异步调用| Service
        Service -->|委托 FileStore| Local
        Local -.->|记录运行观测| Obs
    end
    Local -->|本地文件 I/O| Host["宿主文件系统"]
```

### 文件结构

| 文件 | 职责 | 依据 | 归属任务 |
|---|---|---|---|
| `../CodeAgentContracts/crates/fs-contracts/src/fs.rs` | 最小文件类型、两种写入意图、冲突错误 | `specs/fs-local-service/spec.md` File mutations | 1 |
| `../CodeAgentContracts/crates/fs-contracts/src/services/file_system.rs` | 五个方法与类型化服务门面 | `specs/fs-local-service/spec.md` Core can mount | 1 |
| `../CodeAgentContracts/crates/configuration-and-feature-flags-contracts/src/config/{file_system,mod,profile,validation}.rs` | 保留两项文件配置，拒绝旧配置键 | `specs/fs-local-service/spec.md` A Profile still contains a removed field | 1 |
| `crates/core/plugins/infrastructure/fs/src/{lib,plugin,plugin/file_system}.rs` | 一个本地 Cordis 插件的装配、提供和排空 | `specs/fs-local-service/spec.md` Core can mount | 1 |
| `crates/core/plugins/infrastructure/fs/src/{file_system,file_system/text,file_system/mutation,file_system/atomic,file_system/metrics}.rs` | 普通文件有界读取、原子条件写、作用域内清理 | `specs/fs-local-service/spec.md` Callers can resolve / File mutations | 1 |
| `crates/core/plugins/infrastructure/fs/src/{file_system/directory,file_system/read_state,file_system/sandboxed,plugin/file_access}.rs` | 清理被替代的实现 | 本变更 proposal.md What Changes | 1 |
| `crates/core/plugins/infrastructure/fs/{Cargo.toml,tests/plugin.rs,tests/fs_paginated_read.rs,tests/fs_read_state.rs,tests/fs_service_surface.rs,tests/unit/file_system/read_state.rs}` | 保留并更新本地契约测试，删除越出首版的用例与依赖 | 本文件 Test Design | 1 |
| `crates/core/bootstrap/src/{service/runtime_plugins/file_system,models/session_ports,session_lifecycle,session_deletion}.rs` | Core Profile 装配与退役，清理会话联动 | `specs/fs-local-service/spec.md` Core can mount | 1 |
| `crates/core/bootstrap/tests/{file_system.rs,unit/session_lifecycle/tests.rs}` | 真实启动到关闭的验证与过时用例清理 | 本文件 Test Design | 1 |
| `crates/core/plugins/infrastructure/configuration-and-feature-flags/tests/configuration.rs` | Profile 字段收口验证 | 本文件 Test Design | 1 |
| `Cargo.lock` | 同步移除的 crate 依赖 | `crates/core/plugins/infrastructure/fs/Cargo.toml` | 1 |
| `docs/{codeagent-architecture,plugin-boundaries}.md` | 记录现行服务、能力和配置 | 本变更 proposal.md What Changes | 1 |

### D1-1. Cordis 装配与退役

**装配**

1. 带 Profile 启动时，Core bootstrap 用 `fs.cwd` 和 `fs.max_text_bytes` 构造 `FileSystemConfig`，通过 `BuiltinRuntime::mount_service` 挂载 `FileSystemPlugin`。缺省 `cwd` 取进程启动目录。
2. `prepare` 校验工作目录和文本上限。`apply` 创建当前代次的 `ManagedFileSystem`、目标锁和接纳状态，先用 `ctx.defer` 注册排空回调，再用 `ctx.provide` 注册类型化的 `FileSystemService`。
3. 插件进入 `Active` 后，bootstrap 从 Cordis 按类型取出服务句柄。可信调用方通过 `LocalService::file_system()` 获取服务。

**退役**

1. Core 停机时调用 `BuiltinRuntime::unmount`，等待 Cordis 关闭 `codeagent.fs` 的插件代次并撤销服务注册。
2. 派发前的代次和接纳检查阻止新 I/O 进入。排空回调调用 `close_and_drain`，等待所有已接纳操作退出。接纳凭据保留在阻塞任务内，直到任务退出。
3. 退役后的旧句柄在派发新 I/O 时返回 `Unavailable`。

### D1-2. 写入条件和错误

以目标键取得现有写锁后校验身份和意图，再在已验证的父目录暂存，完成发布前的最后一次检查。原子创建发现对方先发布时映射为 `AlreadyExists`。版本不符返回 `StaleVersion`。提交后无法归属版本时返回空版本，保持已发布的成功结果。暂存校验失败时也尝试清理已创建的暂存项。

- Unix 用父目录句柄建立权限为 0700 的暂存目录，macOS 同时清除继承 ACL。暂存文件以独占创建方式打开，发布前核对目录项和写入句柄的文件身份。发布源位于 Core 运行账号控制的暂存目录，发布目标位于已验证的父目录。
- Windows 从根目录句柄逐级相对打开或创建父目录。并发创建同一目录时，后到的一方重新打开并校验已有目录。暂存创建与提交前后的目标查询均相对父目录句柄执行，发布和失败清理绑定同一写入句柄。版本包含文件系统的变更时间。
- 目标锁表按活跃预留数管理。同目标的最后一个预留释放时，在锁表临界区移除表项。

### D1-3. 服务接口与事件

| 接口 | 输入 | 成功结果与约束 |
|---|---|---|
| `resolve` | 路径、可选工作目录 | 规范化的 `FsTarget`，支持尚不存在的目标。 |
| `stat` | `FsTarget` | `FsStat` 包含类型、大小和版本。目标不存在时返回 `None`。 |
| `read_text` | `FsTarget` | 受 `fs.max_text_bytes` 限制的完整 UTF-8 文本及对应版本。 |
| `read_bytes` | `FsTarget`、最大字节数 | 未超出本次上限时返回普通文件的完整字节。 |
| `write_text` | `FsTarget`、UTF-8 内容、写入意图 | 受文本上限约束，以 `CreateIfAbsent` 或 `ReplaceIfVersion` 原子发布并返回 `FsWriteOutcome`。 |

五个异步方法都接收 `CancellationToken`，直接返回 `Result<T, FsError>`。**业务事件为 0。** `fs` 不定义、发布或订阅业务事件。Cordis 驱动装配和退役，操作次数、耗时、锁等待和版本冲突由 tracing 与 OpenTelemetry 记录。

## Risks / Trade-offs

首版移除的字段会使使用旧显式配置的 Profile 被拒绝。应用外写入者不参与进程内目标锁，发布前版本检查与替换之间由外部协调负责。

## Test Design

| 场景 | 用例 | 期望 |
|---|---|---|
| 同目标并发创建与替换 | `tests/plugin.rs::only_one_writer_can_replace_the_same_observed_version` | 创建冲突码 `already_exists`，替换冲突码 `StaleVersion`，磁盘是唯一成功的完整内容 |
| 暂存发布与回收 | `tests/unit/file_system/path.rs` | 原子发布写入的内容，已提交的目标可通过父目录句柄查询，未提交的暂存释放后删除 |
| 目标锁预留回收 | `tests/unit/file_system/locks.rs::the_last_reservation_removes_the_entry_before_its_arc_drops` | 最后一个预留释放后清理表项，同目标下一次预留可重新建锁 |
| Windows 版本与共享父目录 | `tests/unit/file_system/path/windows.rs` | 变更时间改变时版本变化，并发访问同一新父目录时两次打开均成功 |
| 本地有界读取与取消 | `tests/plugin.rs::local_reads_offer_bounded_bytes_and_utf8` | 四字节原样读取，限制为二时 `TooLarge`，文本访问二进制时 `NotText`，预取消写入返回 `Aborted` 且目标保持 `中\n` |
| Core 启动和退役 | `core-bootstrap/tests/integration/file_system.rs::startup_profile_mounts_local_file_service_until_shutdown` | `stat` 初始为空，写入 `before` 后可读回，同版本替换后磁盘为 `after`，退役后返回 `Unavailable` |
| 不再接受旧配置 | `configuration-and-feature-flags/tests/configuration.rs::sdv_removed_fs_fields_are_rejected` | `fs.backend` 和 `security.file_access` 解析失败 |

## Review Focus

1. 同一版本的两个请求经实际服务并发执行时只有一份结果发布，验证归任务 1 的插件生命周期套件。
2. Core 关闭后继续使用启动时取得的旧文件服务句柄，验证归任务 1 的 Core 启停套件。
3. 显式旧配置不得默认为较宽的本地后端，验证归任务 1 的配置套件。
