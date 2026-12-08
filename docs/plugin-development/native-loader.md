# Core 的原生插件装配

Core 创建 Cordis Runtime 后，先安装 `cordis-loader::LoaderPlugin`，再启动业务插件。`BuiltinRuntime` 将原有插件登记为预链接模块，并通过同一个 `TreeLoader` 配置树安装、停止和替换；CLI 的短生命周期宿主使用仅含预链接模块的控制器。

## 插件与启动参数

插件继续实现普通 `Plugin`。Core 先运行原插件的 `prepare`，保留准备后的输入，再登记模块工厂。工厂复用该准备结果，不要求数据库连接、回调或共享状态可以序列化，也不增加 Config 或 Input 的 Clone 约束。每次安装仍创建独立 Fiber。

例如，会话存储插件继续接收宿主已打开的数据库连接。配置树中的条目保留稳定的插件 ID，模块名使用 `core.builtin/<插件 ID>`，JSON 配置为 `null`；实际启动参数由 Core 持有。停止条目后，工厂不再保留这些参数。重新挂载时使用新的准备结果。

初次安装失败时，Loader 回滚条目并返回错误，诊断保留在树快照的 `last_error`。修正配置后可以重试，不保留半安装条目。版本替换沿用 Loader 的候选准备、清理、安装和恢复流程；恢复不撤销外部业务副作用。

## 原生产物与控制入口

本机服务使用 `<data_dir>/native-plugins/` 作为原生产物的可信根，与现有签名 Worker/Wasm 包目录分开。目录中的文件不会被自动扫描或执行。宿主通过 `LocalService::native_plugin_loader()` 取得控制器，校验产物后登记独立版本名称，再替换配置树中的条目。

默认镜像预算为 512。可信宿主可调用 `cordis_loader::set_native_image_limit(1024)` 扩容；诊断使用 `native_image_diagnostics()`。旧 DLL 保留到 Core 进程退出，客户端退出、插件停止或重建 Runtime 不重置预算。

DLL 加载需要与宿主匹配的工具链、共享运行时及契约构建，当前普通静态发布包不会因为安装 Loader 自动获得动态加载能力。构建和接口说明见 Cordis 仓库的[原生热更新说明](https://gitcode.com/rit-cac/CodeAgent-Cordis/blob/master/docs/native-hot-update.md)。

## 更新边界与责任

- Cordis 负责模块、配置树、生命周期和镜像预算；原生插件不使用 Worker RPC。
- Core 负责启动配置、产物信任、业务服务重新绑定以及更新和恢复的编排。
- 业务插件负责跨版本保留的数据、在途工作和兼容契约。
- 客户端继续连接共享 Core，不加载这些 DLL。

统一装配使现有内置插件进入 Loader 管理，但不等于每个插件已能独立编译和交付 DLL。服务端更新通知、下载验签、动态发布包、重启后的版本选择，以及进行中会话的无感交接仍需后续接入。旧 Arc 和 ServiceRef 不会自动切换；健康观察与退出清理会跟随配置树的当前实例。

现有第三方 Worker/Wasm 的安装和隔离接口继续由应用扩展管理器维护。
