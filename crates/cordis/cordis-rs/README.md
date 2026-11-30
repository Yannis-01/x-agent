# cordis-rs

这是 CodeAgent 的 Rust 插件底座。它负责插件启动和停止、服务依赖、事件通知、后台任务以及资源清理。核心由本项目实现，没有套用其他 Rust Cordis 框架。

目标是在 Rust 中提供 TS Cordis 的功能，并保证在线启用、禁用和换版时，旧调用有明确结果、资源会被清理。接口采用 Rust 类型和显式参数；写法不同的地方需要给出替代方式和测试。

- [Rust Cordis API 参考（HTML）](../../../docs/rust-cordis-api/index.html)：公开 API 的统一阅读入口，按原语解释用途、生命周期和 TS 对应；由源码与既有行为审查生成。
- [设计和使用方法](../../../docs/cordis-native-contract.md)
- [从最小插件开始](../../../docs/cordis-plugin-guide.md)，以及[多种配置的加载示例](examples/typed_loader.rs)

宿主提供 Tokio 执行器。默认构建只有核心功能，定时器、加载器和环境配置分别通过 `timer`、`loader`、`environment` feature 启用。`environment` 为 SDK 增加可选的 regex 依赖。`sdk` 组合核心接口提供便捷操作。普通作者优先使用现有 FunctionPlugin、get/provide、on/once 和五种事件派发原语；固定版本规则直接进入这套契约，不再建立 compat::v4 包装 Context。高级宿主、资源快照和移交能力按需使用。

`loader` 提供 `ModuleCatalog`/`ModuleProvider` 的命名空间导入、来源与依赖图，以及 `ConfigDocument`/`TreeLoader` 的 JSON include、源文件编辑、冲突保存、运行协调与刷新。`ConfigTreePlugin` 用原 Plugin 声明依赖，通过类型化回调重算条件和配置；树 owner 与监听任务随父代次回收。`FiberHandle::entry` 读取 apply 前绑定的 `LoaderEntry`，子插件继承，保存编号与来源并弱关联实例和控制器。服务变化通过 `InternalService` 通知；跨插件对象的调用方与定义位置通过 `Traceable`/`get_traceable` 保存，服务对象使用 `ServiceRef::trace`。具体协议、失败结果和模块导读继续在统一 API 入口与工程跟进维护。

`effect` 可返回单个清理闭包或 `sdk::Effect` 同步/异步清理序列，统一处理初始化失败回滚、在途产出和逆序清理。监听登记可通过 `wrap/wrap_async` 包装，或用 `takeover` 接管；服务读写控制通过普通 `on::<InternalGet/InternalSet>` 登记。行为与完整可运行例子仍从统一 API 页面阅读。
