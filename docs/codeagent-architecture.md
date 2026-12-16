# Core 实现导览

`codeagent-core` 是 Cargo 包名，产出的原生进程入口是 `codeagent`。默认交互命令先发现或启动独立的常驻 Core，再拉起 `bin/tui/codeagent-tui`。同一用户和数据目录的客户端共享宿主；关闭 TUI 不停止 Core。`codeagent --standalone` 在当前进程装配私有 Core，并随 TUI 退出。Cordis 管理插件生命周期与代次资源，应用编排持有 Session 和 Turn 状态。调度器从持久化队列接纳 Turn，按已绑定的模型和能力代次执行。 [启动入口](../apps/server/src/main.rs) · [装配模块](../crates/core/bootstrap/src/lib.rs) · [宿主装配入口](../crates/core/bootstrap/src/service/host_assembly.rs) · [装配计划](../crates/core/bootstrap/src/service/assembly_plan.rs) · [默认装配声明](../crates/core/bootstrap/src/service/default_plan.rs) · [产品定义](../contracts/product-definitions/README.md) · [插件清单](../contracts/core-plugins.json)

启动装配由 `core-bootstrap` 的组合根完成：`HostAssembly` 让产品宿主在默认装配计划之外追加插件与配置，`LocalService::open_with_assembly` 是提交装配扩展的入口；`assembly_plan.rs` 把宿主条目与默认装配锚点合并后按提供方先于消费方排序，`default_plan.rs` 登记默认装配的条目与顺序并用于校验。逻辑插件清单仍由 `contracts/core-plugins.json` 维护，`scripts/generate_core_plugin_catalog.py` 生成 `core-plugin-catalog` 中的 Rust 描述符；产品定义、产品仓脚手架与打包链路见 [contracts/product-definitions](../contracts/product-definitions/README.md)。

[CodeAgentDesign 设计规格](https://atomgit.com/rit-cac/CodeAgentDesign/blob/main/arch_spec/CodeAgent%E6%9E%B6%E6%9E%84%E8%AE%BE%E8%AE%A1%E8%AF%B4%E6%98%8E%E4%B9%A6.md) · [迁移前版本](https://atomgit.com/rit-cac/CodeAgentCore/blob/717d0a294cf757ef6a6044cc0afd429ab90cdf31/docs/codeagent-architecture.md)

执行职责、数据归属、仓库与模块边界及部署场景分别见设计仓的逻辑、开发和运行视图。旧文档的主题、现行章节及需要按版本解释的实现细节见[设计内容对照](detailed-design-index.md#设计内容对照)。

## 客户端与事件

本机客户端通过回环 HTTP 操作会话，通过 WebSocket、SSE 或 HTTP 分页接收事件。重连先读取 Session 快照，再核对会话和序号后续读。持久事件按 Session 排序，实时预览使用连接内的独立序号。回执未确认的写命令沿用原幂等键，状态更新核对版本。浏览器设备使用一次性连接码建立会话，写请求校验 Origin 和 CSRF。

[Rust SDK](../clients/agent-client-sdk/rust/)

## Core 契约与插件宿主

Rust 领域端口、进程内 Service 与传输 DTO 分别由对应 crate 定义。版本化 Worker Protobuf 描述握手、能力、调用标识、deadline、取消、健康及结构化错误。签名插件通过宿主的制品、兼容性与能力核验后进入选路，候选版本就绪后切换新调用，已接纳调用按原代次收尾。

[Core 契约](../crates/core/contracts/) · [装配计划契约](../crates/core/contracts/core-assembly/src/lib.rs) · [插件目录](../crates/core/contracts/core-plugin-catalog/src/lib.rs) · [传输 DTO](https://atomgit.com/rit-cac/CodeAgentContracts/blob/master/crates/core-wire/) · [Worker Protobuf](../contracts/proto/README.md) · [JSON Schema](../contracts/schemas/README.md) · [动态插件发布](operations-and-delivery.md#动态插件发布) · [Cordis 框架（独立工程 CodeAgent-Cordis）](https://atomgit.com/rit-cac/CodeAgent-Cordis)

## 内置文件系统

`codeagent.fs` 由 `FileSystemPlugin` 在 Core 启动时发布。可信调用方通过 `FileStore` 接口解析路径、查询元信息、有界读取文本和字节，并提交原子条件写入。退役时 Cordis 撤销服务，停止接纳新操作并排空已接纳的工作。

写入以经校验的父目录为发布目标。Unix 在该目录下创建 Core 运行账号的私有暂存目录，校验暂存文件与写入句柄的身份后原子发布。Windows 通过父目录句柄创建暂存和检查目标，通过暂存文件句柄发布及失败清理。Windows 版本同时包含最后写入时间和文件系统变更时间。

`CreateIfAbsent` 发现已有普通目标时返回 `AlreadyExists`。`ReplaceIfVersion` 核对预期版本。同一 provider 内，同目标的写入共用锁，最后一个预留释放后移除锁表项。外部写入由发布前的版本复查检测，最后一次检查与替换之间的并发修改由调用方协调。已提交的写入若无法确认新版本，返回空版本供调用方重读。

`fs.cwd` 用于相对路径解析，缺省取 Core 启动目录。`fs.max_text_bytes` 限制文本读写，字节读取的上限由每次调用提供。Profile 在启动时生效。

```yaml
fs:
  cwd: /workspace/project
  max_text_bytes: 16777216
```

[服务契约](https://atomgit.com/rit-cac/CodeAgentContracts/blob/master/crates/fs-contracts/src/services/file_system.rs) · [fs 插件实现](../crates/core/plugins/infrastructure/fs/src/file_system.rs) · [启动装配](../crates/core/bootstrap/src/service/runtime_plugins/file_system.rs) · [Core 启停验证](../crates/core/bootstrap/tests/integration/file_system.rs) · [Cordis 组件测试](../crates/core/plugins/infrastructure/fs/tests/plugin.rs)
