# 产品 CLI 框架

`codeagent-core` 把命令参数交给 bootstrap。Bootstrap 使用 Core 现有的 `BuiltinRuntime`，依次挂载宿主、CLI 编排器及 Flag 命令组。每个插件独占一个 crate，Service 类型、命令声明与事件由 `cmdline-contracts` 提供。

| 插件 | crate | 职责 |
|---|---|---|
| `CmdlineHostPlugin` | `cmdline-host` | 发布原始启动参数、就绪状态和退出请求 Service |
| `CliPlugin` | `cli-framework` | 发布 `CommandRegistry`，等待就绪后解析命令、触发执行前事件、分发并输出结果 |
| `FlagCommandGroupPlugin` | `codeagent-plugin-cli-flag-commands` | 注册版本和帮助，提供这两个命令的执行端口 |

命令组向注册表提供声明和执行端口。解析和帮助使用同一批声明。Cordis 在命令组停用或初始化失败时收回其注册，分发时保护执行端口的生命周期。三个插件激活后，宿主提交应用 Ready。退出时，`BuiltinRuntime` 按挂载的逆序停用三个插件。

```powershell
cargo dev --version
cargo dev --help
cargo dev --output-format json --version
```

版本别名为 `-v` 和 `-V`，帮助别名为 `-h`。通过 `codeagent-core --help` 查看帮助。无参数调用沿用服务入口的用法检查。默认文本格式将结果写到 stdout、诊断写到 stderr。选择 JSON 时，stdout 包含一个结构化结果或命令错误，启动与写入故障通过 stderr 报告。退出码 0 表示成功，1 表示参数错误或执行前终止，2 表示运行故障。

## 执行前检查

Flag 组的帮助和版本在参数校验后直接分发。其余由 `CliPlugin` 执行的命令先触发 `CommandBeforeExecuteEvent`，事件标识为 `cmdline.before_execute`。订阅插件可以执行登录校验、确认操作等前置步骤。监听器通过 `args.console().write(...)` 写入并立即刷新提示。文本模式写到 stdout，JSON 模式写到 stderr，方便调用方继续从 stdout 读取单个结构化结果。

检查通过时，监听器通过 `next.run(args)` 将同一次调用交给后续监听器。没有监听器终止执行时，CLI 默认继续。监听器可以返回 `BeforeExecuteDecision::abort("用户取消操作")`，原因必须含有非空白字符。CLI 随后输出原因、跳过命令分发，并通过 `AppExit` 请求以状态码 1 退出。JSON 错误码为 `cli.execution_aborted`。

`codeagent-core` 的服务启动参数和已有运维子命令仍走现有流程。`codeagent-server` 保留原服务入口和帮助。Windows 开发命令及工作区验证方法见 [本地开发](local-development.md)。
