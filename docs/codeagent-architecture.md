# Core 实现导览

本仓的进程入口为 `codeagent-core`，由 `core-bootstrap` 完成服务装配。Cordis 管理插件生命周期与代次资源，应用编排持有 Session 和 Turn 状态。调度器从持久化队列接纳 Turn，按已绑定的模型和能力代次执行。 [启动入口](../apps/server/src/main.rs) · [装配模块](../crates/core/bootstrap/src/lib.rs) · [插件清单](../contracts/core-plugins.json)

[CodeAgentDesign 设计规格](https://atomgit.com/rit-cac/CodeAgentDesign/blob/main/arch_spec/CodeAgent%E6%9E%B6%E6%9E%84%E8%AE%BE%E8%AE%A1%E8%AF%B4%E6%98%8E%E4%B9%A6.md) · [迁移前版本](https://atomgit.com/rit-cac/CodeAgentCore/blob/717d0a294cf757ef6a6044cc0afd429ab90cdf31/docs/codeagent-architecture.md)

执行职责、数据归属、仓库与模块边界及部署场景分别见设计仓的逻辑、代码和进程视图。旧文档的主题、现行章节及需要按版本解释的实现细节见[设计内容对照](detailed-design-index.md#设计内容对照)。

## 客户端与事件

本机客户端通过回环 HTTP 操作会话，通过 WebSocket、SSE 或 HTTP 分页接收事件。重连先读取 Session 快照，再核对会话和序号后续读。持久事件按 Session 排序，实时预览使用连接内的独立序号。回执未确认的写命令沿用原幂等键，状态更新核对版本。浏览器设备使用一次性连接码建立会话，写请求校验 Origin 和 CSRF。

[Web 客户端](../clients/web/) · [Core SDK](../crates/core/contracts/core-sdk/)

## Core 契约与插件宿主

Rust 领域端口、进程内 Service 与传输 DTO 分别由对应 crate 定义。版本化 Worker Protobuf 描述握手、能力、调用标识、deadline、取消、健康及结构化错误。签名插件通过宿主的制品、兼容性与能力核验后进入选路，候选版本就绪后切换新调用，已接纳调用按原代次收尾。

[Core 契约](../crates/core/contracts/) · [传输 DTO](../crates/core/wire/core-wire/) · [Worker Protobuf](../contracts/proto/README.md) · [JSON Schema](../contracts/schemas/README.md) · [动态插件发布](operations-and-delivery.md#动态插件发布) · [Cordis 框架（独立工程 CodeAgent-Cordis）](https://atomgit.com/rit-cac/CodeAgent-Cordis)

## 内置文件系统

`codeagent.fs` 是可信进程内的类型化服务。Core 启动时挂载本地或受限后端，并按 Profile 决定是否挂载 `fs-observation-policy`。受限后端通过 `codeagent.fs.access-policy` 读取工作区写入策略。路径变更检查基于调用时的规范化身份，进程内同目标写入共用锁。需要进程隔离的调用由执行器承接。

工具通过已授权的 `CallContext` 和 `FileSystemClient` 调用。观测要求关闭时使用无条件写入意图。观测要求开启时，先读、写、编辑记录对应版本，现有文件的覆盖和编辑使用该版本。归档、删除或观测组件退役会清理记录；会话结束时仍在途的操作不会重建记录，迟到的旧结果也不会覆盖更新的观测。`CreateIfAbsent` 使用原子不覆盖发布，在无法提供该原语的卷上返回错误。成功发布的结果可携带空版本，调用方重读后再编辑。

写入经由逐级校验的父目录句柄完成，Unix 上每一级都以不跟随链接的方式打开，Windows 上拒绝 reparse point。暂存、最终版本检查和发布都相对于该句柄，校验后路径被重定向不会把写入移出已授权目录。`ReplaceIfVersion` 对经由本 provider 的写入方按目标锁串行；对外部写入方，发布前的最后一次版本检查能检测到更早的更改，但检查与原子替换之间落盘的更改仍可能被覆盖，需要覆盖此类写入方的调用方应另行协调。

默认使用 `sandboxed` 后端和只读访问策略。下例为 `project` 工作区授予 `/workspace/project` 的写入权限，额外的工作区目录或临时目录可加入同一策略的 `writable_roots`。`cwd` 用于相对路径解析。Profile 的这些设置在启动时应用。

```yaml
core_primitives:
  fs:
    backend: sandboxed
    cwd: /workspace/project
    observation_policy:
      enabled: true
security:
  file_access:
    workspaces:
      project:
        mode: workspace_write
        writable_roots:
          - /workspace/project
```

[服务契约](../crates/core/contracts/core-services/src/base/file_system.rs) · [后端与策略实现](../crates/core/plugins/infrastructure/core-primitives/src/file_system.rs) · [启动装配](../crates/core/bootstrap/src/service/runtime_plugins/file_system.rs) · [启动与会话测试](../crates/core/bootstrap/tests/file_system.rs) · [Cordis 组件测试](../crates/core/plugins/infrastructure/core-primitives/tests/plugin.rs)
