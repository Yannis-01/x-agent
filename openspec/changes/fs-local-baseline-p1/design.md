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

### 文件结构

| 文件 | 职责 | 依据 | 归属任务 |
|---|---|---|---|
| `crates/core/contracts/core-contracts/src/fs.rs` | 最小文件类型、两种写入意图、冲突错误 | `specs/fs-local-service/spec.md` File mutations | 1 |
| `crates/core/contracts/core-services/src/base/file_system.rs` | 五个方法与类型化服务门面 | `specs/fs-local-service/spec.md` Core can mount | 1 |
| `crates/core/contracts/core-contracts/src/config/{file_system,mod,profile,validation}.rs` | 保留两项文件配置，拒绝旧配置键 | `specs/fs-local-service/spec.md` A Profile still contains a removed field | 1 |
| `crates/core/plugins/infrastructure/fs/src/{lib,plugin,plugin/file_system}.rs` | 一个本地 Cordis 插件的装配、提供和排空 | `specs/fs-local-service/spec.md` Core can mount | 1 |
| `crates/core/plugins/infrastructure/fs/src/{file_system,file_system/text,file_system/mutation,file_system/atomic,file_system/metrics}.rs` | 普通文件有界读取、原子条件写、作用域内清理 | `specs/fs-local-service/spec.md` Callers can resolve / File mutations | 1 |
| `crates/core/plugins/infrastructure/fs/src/{file_system/directory,file_system/read_state,file_system/sandboxed,plugin/file_access}.rs` | 清理被替代的实现 | 本变更 proposal.md What Changes | 1 |
| `crates/core/plugins/infrastructure/fs/{Cargo.toml,tests/plugin.rs,tests/fs_paginated_read.rs,tests/fs_read_state.rs,tests/fs_service_surface.rs,tests/unit/file_system/read_state.rs}` | 保留并更新本地契约测试，删除越出首版的用例与依赖 | 本文件 Test Design | 1 |
| `crates/core/bootstrap/src/{service/runtime_plugins/file_system,models/session_ports,session_lifecycle,session_deletion}.rs` | Core Profile 装配与退役，清理会话联动 | `specs/fs-local-service/spec.md` Core can mount | 1 |
| `crates/core/bootstrap/tests/{file_system.rs,unit/session_lifecycle/tests.rs}` | 真实启动到关闭的验证与过时用例清理 | 本文件 Test Design | 1 |
| `crates/core/plugins/infrastructure/configuration-and-feature-flags/tests/configuration.rs` | Profile 字段收口验证 | 本文件 Test Design | 1 |
| `Cargo.lock` | 同步移除的 crate 依赖 | `crates/core/plugins/infrastructure/fs/Cargo.toml` | 1 |
| `docs/{codeagent-architecture,plugin-boundaries}.md` | 记录现行服务、能力和配置 | 本变更 proposal.md What Changes | 1 |

### D1-1. 生命周期与配置

`bootstrap` 以 `Profile.fs.cwd` 或进程启动目录构造 `FileSystemConfig`。插件校验存在的绝对目录和文本上限，注册清理回调并发布服务。仅保留 `cwd` 和 `max_text_bytes` 的字段白名单。

### D1-2. 写入条件和错误

以目标键取得现有写锁后校验身份和意图，再在已验证的父目录暂存，完成发布前的最后一次检查。原子创建发现对方先发布时映射为 `AlreadyExists`。版本不符返回 `StaleVersion`。提交后无法归属版本时返回空版本，保持已发布的成功结果。暂存校验失败时也尝试清理已创建的暂存项。

## Risks / Trade-offs

首版移除的字段会使使用旧显式配置的 Profile 被拒绝。应用外写入者不参与进程内目标锁，发布前版本检查与替换之间由外部协调负责。

## Test Design

| 场景 | 用例 | 期望 |
|---|---|---|
| 同目标并发创建与替换 | `tests/plugin.rs::only_one_writer_can_replace_the_same_observed_version` | 创建冲突码 `already_exists`，替换冲突码 `StaleVersion`，磁盘是唯一成功的完整内容 |
| 本地有界读取与取消 | `tests/plugin.rs::local_reads_offer_bounded_bytes_and_utf8` | 四字节原样读取，限制为二时 `TooLarge`，文本访问二进制时 `NotText`，预取消写入返回 `Aborted` 且目标保持 `中\n` |
| Core 启动和退役 | `core-bootstrap/tests/file_system.rs::startup_profile_mounts_local_file_service_until_shutdown` | `stat` 初始为空，写入 `before` 后可读回，同版本替换后磁盘为 `after`，退役后返回 `Unavailable` |
| 不再接受旧配置 | `configuration-and-feature-flags/tests/configuration.rs::sdv_removed_fs_fields_are_rejected` | `fs.backend` 和 `security.file_access` 解析失败 |

## Review Focus

1. 同一版本的两个请求经实际服务并发执行时只有一份结果发布，验证归任务 1 的插件生命周期套件。
2. Core 关闭后继续使用启动时取得的旧文件服务句柄，验证归任务 1 的 Core 启停套件。
3. 显式旧配置不得默认为较宽的本地后端，验证归任务 1 的配置套件。
