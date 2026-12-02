# 产品 CLI 框架

`codeagent-core` 把命令参数交给 bootstrap。Bootstrap 使用 Core 现有的 `BuiltinRuntime`，依次挂载宿主、CLI 编排器及 Flag 命令组。每个插件独占一个 crate，Service 类型、命令声明与事件由 `cmdline-contracts` 提供。

| 插件 | crate | 职责 |
|---|---|---|
| `CmdlineHostPlugin` | `cmdline-host` | 发布原始启动参数、就绪状态和退出请求 Service |
| `CliPlugin` | `cli-framework` | 发布 `CommandRegistry`，等待就绪并解析、授权、执行、呈现一次命令 |
| `FlagCommandGroupPlugin` | `codeagent-plugin-cli-flag-commands` | 注册版本和帮助，提供这两个命令的执行端口 |

命令组向注册表提供声明和执行端口。解析和帮助使用同一批声明。Cordis 在命令组停用或初始化失败时收回其注册，分发时保护执行端口的生命周期。三个插件激活后，宿主提交应用 Ready。退出时，`BuiltinRuntime` 按挂载的逆序停用三个插件。

```powershell
cargo run dev --version
cargo run dev --help
cargo run dev --output-format json --version
```

版本别名为 `-v` 和 `-V`，帮助别名为 `-h`。通过 `codeagent-core --help` 查看帮助。无参数调用沿用服务入口的用法检查。默认文本格式将结果写到 stdout、诊断写到 stderr。选择 JSON 时，stdout 包含一个结构化结果或命令错误，启动与写入故障通过 stderr 报告。退出码 0 表示成功，1 表示参数错误或授权拒绝，2 表示运行故障。

`codeagent-core` 的服务启动参数和已有运维子命令仍走现有流程。`codeagent-server` 保留原服务入口和帮助。Windows 开发命令及工作区验证方法见 [本地开发](local-development.md)。
