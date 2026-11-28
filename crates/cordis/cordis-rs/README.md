# cordis-kernel

此目录是 CodeAgent 进程内插件运行时的实现入口，负责 Plugin / Fiber 生命周期、类型化 Service 依赖、Event 分发和运行代次资源清理。按主设计直接完成自研实现。Cargo 包名为 `cordis-kernel`。服务端启动入口和运行插件直接使用本包。

参见 [cordis-kernel 运行时主设计](../../../docs/plugin-runtime-architecture.md) 和 [CodeAgent 开发视图](../../../docs/codeagent-architecture.md#372-开发视图)。
