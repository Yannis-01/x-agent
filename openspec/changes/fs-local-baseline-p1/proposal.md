## Why

Core 需要先交付一个可独立装配和验证的本地文件原语。设计仓《详细设计-内核-基础设施-10-文件系统能力》确定以 DSH 的 `dsh-fs` 契约与 `dsh-fs-local` 本地后端为首版参考。

## What Changes

- 将 `codeagent.fs` 收口为本地路径解析、元信息、有界读取与原子条件写入。一个 `FileSystemPlugin` 负责 Cordis 发布和退役。
- 删除首版交付面之外的端口、实现、配置和所对应的过时测试。移除与会话生命周期的文件状态清理接线。
- 通过真实 Core 启动与关闭验证 Profile、Cordis 服务发现和本地文件行为。

## Capabilities

### New Capabilities

- `fs-local-service`：可信 Core 调用的最小本地文件服务及其生命周期。

### Modified Capabilities

## Impact

涉及 Core 公共契约、基础设施 `fs` 插件、Profile、bootstrap 及对应测试。替代旧分支的活跃 `fs-occ-provider-p1` 规格。命令沙箱联动另行设计。
