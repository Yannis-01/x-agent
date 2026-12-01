# Cordis Loader

插件作者使用 `cordis-rs::Plugin` 和 `PluginRunContext`，一方和三方采用同一写法。本 crate 供宿主使用，负责把普通 Rust library 插件编译并挂入运行中的 Cordis。插件不依赖本 crate，也不编写 Worker 协议或动态库导出函数。

插件导出普通工厂，例如 `pub fn plugin() -> Greeting`；这是加载入口，插件主体仍是原来的 `Plugin`。默认从 JSON 配置反序列化原 `Config`，再调用原 `prepare`。需要自行转换配置时，可选择返回 `PreparedPlugin<P>` 的普通工厂。可编译示例在 `examples/plugins/cordis-plugin`，不是另一种 Plugin trait。

宿主通过 `LoaderPlugin` 发布 `PluginLoader`，调用 `load`、`replace`、`unload`。`watch` 和 `watch_directory` 提供 HMR，仍由宿主登记资源并负责停止。开发启动入口与配置见 [插件指南](../../../docs/cordis-plugin-guide.md#同一套插件写法与源码热更新)。

`LoaderPlugin` 同时发布管理同一实际控制器的 `TreeLoader`。宿主用 `register_source` 登记名称与 `BuildSpec`，导入时编译原插件，源码依赖失效后重新构建；也可用 `register_module` 登记已有不可变产物、Cargo manifest 和依赖来源。`module_catalog` 提供命名空间、异步导入、模块图和失效传播，执行由 `NativeModuleProvider` 完成。`configuration()` 提供具名配置树的增删改、include 刷新、冲突保存及运行协调；停用项只准备配置，启用后才调用原插件。跨控制器移动采用清理与重新装配，失败报告和源树恢复可查询，不保证保留 Fiber ID。

内部构建器生成模块入口、复用宿主实际 Core/契约产物并检查兼容性；`__private` 只供生成代码使用，不是作者 SDK。原 `cordis-worker-sdk` 已撤除。已有应用 Worker 的协议与沙箱仍由应用管理。

当前是受信任本机开发实现：需要同一工具链、动态 Core 和保留的 Cargo 构建产物。不是稳定 Rust ABI 或沙箱；旧代码最多保留 64 个模块直到进程退出。正式包接入、无限换版、状态迁移与完整取消恢复策略仍未完成，参见 FU-004/FU-006。

验证入口：

```text
cargo test -p cordis-loader --lib --test plugin
python -B scripts/run_cordis_dev.py --package cordis-loader --example native_plugin_host --target-dir target/cordis-native -- tmp/cordis-native-check
```

第二条会真实编译和修改普通插件，检查类型化服务/事件、失败回退、具名源码导入、依赖变化重建和编译失败保留旧实例、全新共享契约的两个插件互调、配置增删和资源清理。当前本机实测平台为 Windows；其他平台由 CI 验证，不能引用 Windows 结果代替。
