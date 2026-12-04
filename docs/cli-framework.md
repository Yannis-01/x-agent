# 产品 CLI 框架

`codeagent` 和 `codeagent-core` 把命令参数交给 bootstrap。Bootstrap 使用 Core 现有的 `BuiltinRuntime` 挂载 CLI 宿主、编排器和命令组。命令组各自独占一个 crate，Service 类型、命令声明与事件由 `cmdline-contracts` 提供。

| 插件 | crate | 职责 |
|---|---|---|
| `CmdlineHostPlugin` | `cmdline-host` | 发布原始启动参数、就绪状态和退出请求 Service |
| `CliPlugin` | `cli-framework` | 发布 `CommandRegistry`，等待就绪后解析命令、触发执行前事件、分发并输出结果 |
| `FlagCommandGroupPlugin` | `codeagent-plugin-cli-flag-commands` | 注册版本和帮助，提供这两个命令的执行端口 |
| `ServerLaunchPlugin` | `codeagent-plugin-cli-serve-commands` | 提供 `ServerLaunchService`；启动实现由 bootstrap 给出 |
| `ServeCommandGroupPlugin` | `codeagent-plugin-cli-serve-commands` | 注册 `serve`，校验参数后通过 `ServerLaunchService` 启动服务；启动请求和 Service 槽定义在该插件 crate 内 |
| `TuiCommandGroupPlugin` | `codeagent-plugin-cli-tui-commands` | 为 `codeagent` 注册无参数入口，启动终端客户端并等待它退出 |
| `PermissionHostPlugin` | `codeagent-plugin-cli-permission-commands` | 提供 `PermissionService`，把命令转给权限插件发布的服务 |
| `PermissionCommandGroupPlugin` | `codeagent-plugin-cli-permission-commands` | 注册 `permission` 的四个命令；请求和 Service 槽定义在该插件 crate 内 |

命令组向注册表提供声明和执行端口。解析和帮助使用同一批声明。Cordis 在命令组停用或初始化失败时收回其注册，分发时保护执行端口的生命周期。上述插件激活后，宿主提交应用 Ready。退出时，`BuiltinRuntime` 按挂载的逆序停用它们。

```powershell
cargo dev --version
cargo dev --help
cargo dev --output-format json --version
```

版本别名为 `-v` 和 `-V`，帮助别名为 `-h`。通过 `codeagent --help` 查看帮助。默认文本格式将结果写到 stdout、诊断写到 stderr。选择 JSON 时，stdout 包含一个结构化结果或命令错误，启动与写入故障通过 stderr 报告。退出码 0 表示成功，1 表示参数错误或执行前终止，2 表示运行故障。

## TUI 启动

直接运行 `codeagent` 即可打开 TUI。命令组默认从 `codeagent` 所在目录启动 `codeagent-tui`，子进程继承当前终端的标准输入和输出。单独构建的 TUI 可以通过 `CODEAGENT_TUI_EXECUTABLE` 指定。仓库内的 TUI 会先显示欢迎界面，可按 Enter 新建会话或输入 `/quit` 退出。裸 `codeagent-core` 继续使用服务参数。

## serve 命令

```powershell
codeagent serve --config-dir <path> [--host <loopback>] [--port <port>] [--settings <profile.yaml>] [--skip-safe-check] [--token <token>]
```

`serve` 在当前进程启动本机服务，供 SDK 启动器作为子进程拉起，与 `codeagent-server serve` 的启动行为一致。`--config-dir` 必填；`--host` 只接受回环地址或 `localhost`；`--port` 省略或为 0 时选择空闲端口；`--settings` 指定 YAML profile；`--skip-safe-check` 为启动器兼容参数，Rust 侧的安全检查始终执行。`--token` 指定 HTTP API 使用的 Bearer 令牌，省略时由服务生成；令牌会出现在进程参数中，仅适合在可信的本机环境使用。

服务开始监听后向 stdout 写出一行就绪信息，调用方按 `type` 过滤这一行：

```json
{"type":"codeagent.server.ready","base_url":"http://127.0.0.1:<port>","auth":{"scheme":"bearer","token":"<token>"},"pid":<pid>,"version":"<version>"}
```

地址和端口在 `base_url` 中，鉴权令牌在 `auth.token` 中；指定 `--token` 时它就是该令牌，否则由服务生成。服务停止后 CLI 才呈现命令结果，就绪行不受 `--output-format` 影响。启动失败时原因写到 stderr，退出码为 2。普通命令收到第一次 Ctrl+C 就以 2 退出；服务运行中，第一次 Ctrl+C 让服务排空后以 0 退出，再次按下才以 2 强制退出。参数含有非 UTF-8 内容时，`serve` 改走按原始参数解析的旧入口。

## permission 命令

```powershell
codeagent-core permission modes [--session <id>] [--directory <dir>]
codeagent-core permission rules [--behavior allow|deny|ask] [--directory <dir>]
codeagent-core permission add-rule --tool <name> [--content <text>] --behavior allow|deny|ask [--source user|project|local] [--directory <dir>]
codeagent-core permission delete-rule --tool <name> [--content <text>] --behavior allow|deny|ask [--source user|project|local] [--directory <dir>]
```

| 命令 | 作用 |
|---|---|
| `permission modes` | 列出当前可用的权限模式；不带会话和工作目录时只返回 `default` |
| `permission rules` | 列出各配置来源里的权限规则，可按行为过滤 |
| `permission add-rule` | 向配置文件追加一条规则，默认写入项目本地配置 |
| `permission delete-rule` | 按规则的书写形式从配置文件删除一条规则 |

规则写成 `工具名` 或 `工具名(规则内容)`，例如 `Bash` 或 `Bash(git status)`。`--source` 只能是用户配置（`user`）、项目配置（`project`）或项目本地配置（`local`）；内置规则和启动参数里的规则不能通过这些命令修改。删除不存在的规则会以运行故障结束。

这些命令在当前进程里挂载配置插件和权限插件，直接读写配置文件，不需要先启动服务。JSON 模式在 `data` 里给出 `modes` 或 `rules`。

## 执行前检查

Flag 组的帮助和版本在参数校验后直接分发。其余由 `CliPlugin` 执行的命令先触发 `CommandBeforeExecuteEvent`，事件标识为 `cmdline.before_execute`。订阅插件可以执行登录校验、确认操作等前置步骤。监听器通过 `args.console().write(...)` 写入并立即刷新提示。文本模式写到 stdout，JSON 模式写到 stderr，方便调用方继续从 stdout 读取单个结构化结果。

检查通过时，监听器通过 `next.run(args)` 将同一次调用交给后续监听器。没有监听器终止执行时，CLI 默认继续。监听器可以返回 `BeforeExecuteDecision::abort("用户取消操作")`，原因必须含有非空白字符。CLI 随后输出原因、跳过命令分发，并通过 `AppExit` 请求以状态码 1 退出。JSON 错误码为 `cli.execution_aborted`。

`codeagent-core` 的服务启动参数（`--data-dir` 等）和已有运维子命令仍走现有流程。`codeagent-server` 保留原服务入口、原 `serve` 入口和帮助。Windows 开发命令及工作区验证方法见 [本地开发](local-development.md)。
