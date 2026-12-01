# 04 · 插件配置

示例把 `Welcome` 作为问候前缀交给目录工厂；进程内插件另外演示把 `String` 作为 `Plugin::Config` 传给 `PreparedPlugin::prepare`。实际项目可改为带字段的配置类型，并在准备阶段校验必填项、范围和默认值。

动态包使用 manifest 声明配置和状态 Schema；部署值的解析、路由绑定及凭据由宿主管理。不要把访问令牌私自写进 manifest、制品或日志，也不要把运行时业务状态混作配置。发布前检查升级是否需要状态迁移。

参考：[动态插件包要求](../operations-and-delivery.md#动态插件发布)、[服务配置实现](../../crates/core/plugins/infrastructure/configuration-and-feature-flags)。

## 动手：验证配置确实改变行为

在仓库根目录运行：

```sh
cargo run --locked -p codeagent-tutorial-greet-tool --example run -- Ada Welcome
cargo run --locked -p codeagent-tutorial-greet-tool --example run -- Ada Hello
```

两次输出分别为 `Welcome, Ada!` 和 `Hello, Ada!`。在命令末尾追加 `--uppercase` 可以开启配置里的大写转换。参数顺序是名字、前缀；入口在缺省时分别使用 `CodeAgent`、`Hello`。这里的前缀属于启动配置，名字属于每次调用的输入，不能把两者合并进配置。

进程内插件需要拒绝空前缀时，在 `Plugin` 实现内将 `PrepareError` 换成自定义配置错误，并检查 `prefix.trim().is_empty()`；通过 `PreparedPlugin::prepare(plugin, config).is_err()` 验证错误在 `spawn` 之前出现。动态包则先对照清单声明的 Schema 验证部署值，再验证启动返回的健康状态。不要把通过 Schema 验证当成外部依赖已可用。
