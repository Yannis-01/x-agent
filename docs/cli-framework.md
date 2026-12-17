# 产品 CLI 框架

`codeagent` 把命令参数交给 bootstrap。Bootstrap 使用 Core 现有的 `BuiltinRuntime`，依次挂载宿主、CLI 编排器、服务启动端口、Serve 命令组、插件管理服务、插件命令的数据端口、Plugin 命令组、无头运行的数据端口、无头命令组、系统命令组及 Flag 命令组。命令组各自独占一个 crate，Service 类型、命令声明与事件由 `cmdline-contracts` 提供。

| 插件 | crate | 职责 |
|---|---|---|
| `CmdlineHostPlugin` | `cmdline-host` | 发布原始启动参数、就绪状态和退出请求 Service |
| `CliPlugin` | `cli-framework` | 发布 `CommandRegistry`，等待就绪后解析命令、触发执行前事件、分发并输出结果 |
| `FlagCommandGroupPlugin` | `codeagent-plugin-cli-flag-commands` | 注册版本、帮助和 `--health-check`，提供这些命令的执行端口 |
| `HealthCheckHostPlugin` | `codeagent-plugin-cli-flag-commands` | 提供 `HealthCheckService`；探测由 bootstrap 转给安装器使用的一次性健康检查 |
| `GenerateCommandGroupPlugin` | `codeagent-plugin-cli-system-commands` | 注册 `generate`，通过 `core_openapi` 导出 OpenAPI 规格 |
| `ServerLaunchPlugin` | `codeagent-plugin-cli-serve-commands` | 提供 `ServerLaunchService`；启动实现由 bootstrap 给出 |
| `ServeCommandGroupPlugin` | `codeagent-plugin-cli-serve-commands` | 注册 `serve`，校验参数后通过 `ServerLaunchService` 启动服务；启动请求和 Service 槽定义在该插件 crate 内 |
| `TuiCommandGroupPlugin` | `codeagent-plugin-cli-tui-commands` | 接收交互调用的原始参数，启动独立 CodeAgentTUI 进程并等待它退出 |
| `PluginCheckHostPlugin` | `codeagent-plugin-cli-plugin-commands` | 提供 `PluginCheckService`；校验由 bootstrap 转给插件管理服务 |
| `AgentHostPlugin` | `codeagent-plugin-cli-agent-commands` | 提供 `AgentService`；bootstrap 按需挂载子代理目录 |
| `AgentCommandGroupPlugin` | `codeagent-plugin-cli-agent-commands` | 注册 `agents list/show/delete` |
| `McpHostPlugin` | `codeagent-plugin-cli-mcp-commands` | 提供 `McpService`；bootstrap 按需挂载工具运行时、子进程执行器和 MCP 客户端 |
| `McpCommandGroupPlugin` | `codeagent-plugin-cli-mcp-commands` | 注册 `mcp list/get/remove/add-json/refresh` |
| `PluginManagementHostPlugin` | `codeagent-plugin-cli-plugin-commands` | 提供 `PluginManagementHost`；bootstrap 按需挂载插件管理服务 |
| `PluginCommandGroupPlugin` | `codeagent-plugin-cli-plugin-commands` | 注册 `plugin validate/list/detail/install/uninstall/enable/disable` 和 `plugin marketplace`，命令组别名 `plugins` |
| `SkillHostPlugin` | `codeagent-plugin-cli-skill-commands` | 提供 `SkillService`；bootstrap 按需挂载技能目录 |
| `SkillCommandGroupPlugin` | `codeagent-plugin-cli-skill-commands` | 注册 `skills list/show/delete` |
| `CommandHostPlugin` | `codeagent-plugin-cli-command-commands` | 提供 `CommandService`；bootstrap 按需挂载命令目录 |
| `CommandCommandGroupPlugin` | `codeagent-plugin-cli-command-commands` | 注册 `command list/show/delete`，命令组别名 `cmd`、`commands` |
| `SessionHostPlugin` | `codeagent-plugin-cli-session-commands` | 提供 `SessionService`；bootstrap 按需挂载转录、会话元数据和会话服务 |
| `SessionCommandGroupPlugin` | `codeagent-plugin-cli-session-commands` | 注册 `sessions list/delete` |
| `ModelHostPlugin` | `codeagent-plugin-cli-model-commands` | 提供 `ModelService`；bootstrap 按需挂载用户设置并读取已配置的 provider |
| `ModelCommandGroupPlugin` | `codeagent-plugin-cli-model-commands` | 注册 `models` |
| `UpdateHostPlugin` | `codeagent-plugin-cli-update-commands` | 提供 `UpdateService`；bootstrap 按需挂载发布查询 facade |
| `UpdateCommandGroupPlugin` | `codeagent-plugin-cli-update-commands` | 注册 `update` 及 `--update`、`--upgrade` 别名 |
| `HeadlessCommandGroupPlugin` | `codeagent-plugin-cli-headless-commands` | 注册 `-p` / `--print <prompt>` |

命令组向注册表提供声明和执行端口。解析和帮助使用同一批声明。Cordis 在命令组停用或初始化失败时收回其注册，分发时保护执行端口的生命周期。上述插件激活后，宿主提交应用 Ready。退出时，`BuiltinRuntime` 按挂载的逆序停用它们。

```powershell
cargo dev --version
cargo dev --help
cargo dev --output-format json --version
```

版本别名为 `-v` 和 `-V`，帮助别名为 `-h`。通过 `codeagent --help` 查看帮助。单独部署 Core 时，无参数调用显示命令帮助。默认文本格式将结果写到 stdout、诊断写到 stderr。选择 JSON 时，stdout 包含一个结构化结果或命令错误，启动与写入故障通过 stderr 报告。退出码 0 表示成功，1 表示参数错误或执行前终止，2 表示运行故障。
## TUI 启动

`codeagent` 优先处理已注册的 CLI 命令，例如 `--version` 和 `serve --help`。桌面包把无参数调用、初始提示词和会话恢复参数交给 TUI 命令组。默认发现或启动常驻 Core，就绪后启动独立 TUI 子进程，传递剩余的操作系统参数并继承当前终端。入口会先处理本次启动的设置和前置的 `--standalone`。用 `codeagent -- "--version"` 可以将看起来像命令选项的文字作为初始提示词。 [数据目录与客户端生命周期](local-development.md#共享宿主与-standalone)

## 本次启动的设置

本地交互和 `-p` 都支持以下写法。请从产品入口 `codeagent` 启动。

```powershell
codeagent --settings '.\profiles\work.json'
codeagent --settings '{"permissions":{"defaultMode":"plan"}}'
codeagent -p '概括这个项目' --settings '{"disableAllHooks":true}' --setting-sources user,project
codeagent --setting-sources= --settings '.\one-run.json'
```

`--settings` 接收一个文件路径或内联 JSON 对象。相对路径从启动目录解析。文件沿用 Settings 文件解析规则，支持 JSONC。内联内容必须是严格 JSON。输入上限为 4 MiB。文件缺失、载体格式错误、选项重复或来源名无效时退出码为 1。已注册字段未通过配置校验时，整个 Flag 层不参与合并，工作区诊断保留失败原因。

工作区依次合并插件默认值、用户、用户本地、附加、项目、项目本地和 Flag。Flag 只读，启动时加载一次，不写回持久层。TUI 的 `/config` 展示用户公开配置叠加 Flag 后的结果，模型选择仍由模型服务管理。更换用户文件目录请使用 `CODEAGENT3_SETTINGS_DIR`。

`--setting-sources` 接收逗号分隔的文件来源列表，支持 `user`、`project`、`local`，以及全名 `userSettings`、`userLocalSettings`、`additionalSettings`、`projectSettings`、`localSettings`。顺序和重复项不影响优先级。省略时启用全部文件层，空列表只保留插件默认值和 Flag。选择来源会影响模型接入的发现，例如去掉 user 会排除用户文件中的接入。

指定任一启动设置时，命令使用随本次调用退出的私有 Core，且无法与外部服务连接选项合用。会话记录按配置内容和来源集合保存在默认运行数据目录的 `cli-settings` 子目录中，与普通常驻会话分开。相同配置并发启动时各自持有独立目录，后续启动优先复用空闲目录。

内联 JSON 可能出现在终端历史和进程参数中，敏感设置请使用受保护的文件。Core 在 `CODEAGENT3_CONFIG_DIR` 或 `~/.cac` 下的 `flag-tmp` 缓存内联文件，文件名按内容的 SHA-256 生成。创建新缓存时清理超过 7 天的旧缓存。TUI 和 Shell 子进程通过 `CODEAGENT3_FLAG_SETTINGS_PATH` 取得文件路径，无覆盖时传空值。本地子命令优先使用显式 `--settings`，其次读取继承的路径。SDK 启动的 `serve` 也读取继承路径，并保留自己的 YAML 参数。常驻 Core 不从启动者继承临时层。

## serve 命令

```powershell
codeagent serve [--config-dir <path>] [--host <loopback>] [--port <port>] [--inspector <port>] [--settings <profile.yaml>] [--skip-safe-check] [--token <token>]
```

`serve` 在当前进程启动本机服务，供 SDK 启动器作为子进程拉起。`--config-dir` 必填；`--host` 只接受回环地址或 `localhost`；`--port` 省略或为 0 时选择空闲端口；`--inspector <port>` 额外在 `127.0.0.1:<port>` 启动开发者 inspector 页面（未指定时不监听、不采集）；`--settings` 指定 YAML profile；`--skip-safe-check` 为启动器兼容参数，Rust 侧的安全检查始终执行。`--token` 指定 HTTP API 使用的 Bearer 令牌，省略时由服务生成；令牌会出现在进程参数中，仅适合在可信的本机环境使用。

服务开始监听后向 stdout 写出一行就绪信息，调用方按 `type` 过滤这一行：

```json
{"type":"codeagent.server.ready","base_url":"http://127.0.0.1:<port>","auth":{"scheme":"bearer","token":"<token>"},"pid":<pid>,"version":"<version>"}
```

地址和端口在 `base_url` 中，鉴权令牌在 `auth.token` 中；指定 `--token` 时它就是该令牌，否则由服务生成。服务停止后 CLI 才呈现命令结果，就绪行不受 `--output-format` 影响。启动失败时原因写到 stderr，退出码为 2。普通命令收到第一次 Ctrl+C 就以 2 退出；服务运行中，第一次 Ctrl+C 让服务排空后以 0 退出，再次按下才以 2 强制退出。参数含有非 UTF-8 内容时，`serve` 改走按原始参数解析的旧入口。

## 健康检查

```powershell
codeagent --health-check
```

在临时数据目录启动一次完整服务并探测 `/health`，通过后输出 `OK`、退出码 0；探测失败以运行故障结束，退出码 2。它是安装器用来验证候选进程的诊断命令，不读取用户的常驻数据目录，也不触发登录等执行前事件。JSON 输出格式下结果为 `{"healthy": true}`。

## 规格生成

```powershell
codeagent generate [--output <path>]
```

导出当前构建的 OpenAPI 规格。省略 `--output` 时把规格 JSON 写到 stdout；给出 `--output` 时写入文件并输出写入路径。规格由 `core_openapi` 生成，命令组只负责参数解析与写出。

## mcp 命令

```powershell
codeagent mcp list
codeagent mcp get <name>
codeagent mcp remove <name> [--scope <scope>]
codeagent mcp add-json <name> <json> [--scope <scope>]
codeagent mcp refresh
```

`mcp` 命令在执行时按需挂载工具运行时、子进程执行器和 MCP 客户端（`codeagent.mcp`）并进程内调用，不走 HTTP。挂载前占用数据目录锁；目录被其他进程占用时报告 "mcp data directory is already in use"，退出码 2。`--scope` 只接受 `local`、`project`、`user`。`mcp add-json` 的 JSON 按 MCP 传输定义解析（`type` 为 `stdio`、`http` 或 `sse`）；`mcp refresh` 对每个已配置的服务器重新连接并刷新工具清单。连接失败不作为命令错误，状态体现在结果里。`mcp add` 和 `mcp serve` 没有对应后端（AI Market 未对接），不注册。

## agents 命令

```powershell
codeagent agents list [--json]
codeagent agents show <name> [--json]
codeagent agents delete <name> [--scope user|project]
```

`agents` 命令在执行时按需挂载子代理目录（`codeagent.subagent.catalog`）并进程内调用，不走 HTTP。`list` 和 `show` 接受 `--json`，输出该命令的数据文档而不是人类可读文本。`agents add` 设计为从 AI Marketplace 添加，Core 未对接 AI Market，不注册。

## skills 命令

```powershell
codeagent skills list [--json]
codeagent skills show <name> [--json]
codeagent skills delete <name> [--scope user|project|local]
```

`skills` 命令在执行时按需挂载技能目录（`codeagent.skill.catalog`）并进程内调用，不走 HTTP。挂载前占用数据目录锁；目录被其他进程占用时报告 "skills data directory is already in use"，退出码 2。`list` 和 `show` 接受 `--json`，输出该命令的数据文档而不是人类可读文本。`skills delete --scope` 默认 `user`，只接受 `user`、`project`、`local`，`global` 是 `user` 的兼容别名。

## command 命令

```powershell
codeagent command list [--json]
codeagent command show <name> [--json]
codeagent command delete <name>
```

`command` 命令（别名 `cmd`、`commands`）在执行时按需挂载命令目录（`codeagent.command.catalog`）并进程内调用，不走 HTTP。挂载前占用数据目录锁；目录被其他进程占用时报告 "commands data directory is already in use"，退出码 2。`list` 和 `show` 接受 `--json`，输出该命令的数据文档而不是人类可读文本。`skills add` 和 `command add` 没有对应后端，不注册；扩展安装由 `plugin marketplace` 完成。

## sessions 命令

```powershell
codeagent sessions list [--all]
codeagent sessions delete <session-id>
```

`sessions` 在执行时按需挂载转录、会话元数据和会话服务（`codeagent.context.session`）并进程内调用，不走 HTTP。挂载前占用数据目录锁；目录被其他进程占用时报告 "session data directory is already in use"，退出码 2。`sessions list` 默认以当前工作目录为过滤条件，`--all` 列出所有项目；`sessions delete` 对不存在的会话返回 `removed=false`、退出码 0。`log` 需要日志归档后端，Core 没有对应实现，不注册。

## models 与 update 命令

```powershell
codeagent models [--verbose]
codeagent update
codeagent --update
codeagent --upgrade
```

`models` 在执行时按需挂载用户设置（`codeagent.settings.model-providers`）并读取已配置的 provider 及其模型，进程内调用，不走 HTTP。默认输出 `provider  model` 文本列表；`--verbose` 输出 Core 模型目录的全部字段（provider 标识、模型列表、默认模型、不可用原因）的 JSON。设计写的 `-v` 与顶层 `--version` 的短拼写冲突，子命令上只提供 `--verbose`。`update` 在执行时按需挂载发布查询 facade（`codeagent.updates.query.v1`），通过 `UpdateFacadeService` 完成检查、下载和安装；`--update` 和 `--upgrade` 是同一命令的 flag 别名。构建没有配置发布端点时，`update` 报告没有配置更新源，退出码 0。

## plugin 命令

```powershell
codeagent plugin validate <package>
codeagent plugin list [--scope user|project|local] [--builtin] [--enabled] [--disabled] [--search <text>] [--json]
codeagent plugin detail <plugin> [--scope <scope>]
codeagent plugin install <plugin>[@<marketplace>] [--scope <scope>]
codeagent plugin uninstall <plugin> [--scope <scope>] [--keep-data]
codeagent plugin enable <plugin>
codeagent plugin disable <plugin>
codeagent plugin marketplace list [--json]
codeagent plugin marketplace add <source>
codeagent plugin marketplace remove <name>
codeagent plugin marketplace update [name]
```

`plugin validate` 校验一个已签名的插件包，不安装它。命令组也可以写成 `plugins`，例如 `plugins validate <package>`。命令名区分大小写，必须按小写书写。

校验由插件管理模块的服务完成，CLI 只负责读取文件、转交参数和呈现结果：校验通过时输出插件的标识、版本、运行时和发布者；文件不存在或包未通过校验时以运行故障结束，退出码为 2；缺少包路径时以参数错误结束，退出码为 1。

其余子命令在执行时按需挂载插件管理服务（`codeagent.plugin.management`）并进程内调用，不走 HTTP。挂载前占用数据目录锁；目录被其他进程占用时报告 "plugin management data directory is already in use"，退出码 2。`--scope` 只接受 `user`、`project`、`local`，安装和卸载默认 `user`。没有挂载配置模块时，`enable` 和 `disable` 由服务拒绝。`plugin update` 和 `plugin add` 依赖 AI Market 或远程 marketplace，Core 未对接，不注册；`marketplace add` 只接受本地目录或 `marketplace.json` 文件，远程源暂不支持。

## 无头模式

```powershell
codeagent -p <prompt> [--model <provider>/<model>] [--agent <name>] [--permission-mode <mode>] [--system-prompt <text> | --system-prompt-file <path>] [--tools <names> | --allowed-tools <names>] [--disallowed-tools <names>] [--add-dir <directories>] [--replay-user-messages]
codeagent --print <prompt> [...]
```

在当前进程内按服务端的方式启动一次服务，提交一条提示词，等待运行结束后把模型回复写到标准输出，随后停止服务并退出。每次运行使用新的会话。数据目录默认是当前用户主目录下的 `.cac`，服务端正在使用同一目录时无法运行。

无头入口尚未改为共享宿主客户端。默认 TUI 留下的常驻 Core 正在使用该目录时，为无头命令设置独立的绝对 `CODEAGENT3_CONFIG_DIR`，或先显式停止共享宿主。

| 选项 | 作用 |
|---|---|
| `--model <provider>/<model>` | 指定模型；省略时由运行时使用默认模型 |
| `--agent <name>` | 传给会话创建的 `agent` 字段，并写入运行时 `AgentOptions.agent_type` |
| `--permission-mode <mode>` | 设置新会话权限模式：`default`、`plan`、`acceptEdits`、`bypassPermissions`、`dontAsk` 或 `auto` |
| `--system-prompt <text>` 或 `--system-prompt-file <path>` | 用给定的文本替换默认系统提示词，两者不能同时使用 |
| `--tools <names>` 或 `--allowed-tools <names>` | 只保留列出的工具，逗号分隔；两者是同一个选项，不能同时使用 |
| `--disallowed-tools <names>` | 禁用列出的工具，优先于白名单 |
| `--add-dir <directories>` | 逗号分隔的绝对路径目录，作为新会话的额外工作目录；只对该会话生效，不写入任何文件 |
| `--replay-user-messages` | 输出回复之前先打印提示词 |

`--model`、`--agent` 和 `--permission-mode` 同时写入 `CreateSessionParams` 的对应字段；`--model` 还会写入 `AgentOptions.model`，供当前 agent-runtime 实际使用。`--agent` 同时写入 `AgentOptions.agent_type`，避免依赖未定义的自定义扩展键。会话模块当前尚未消费 `CreateSessionParams.agent/model`，但 `permission_mode` 已由会话创建流程实际应用。模型看到的工具清单来自上下文模块经 Tool Runtime 组装的结果：文件、搜索、Shell 等已注册工具都会随请求下发；`--tools`、`--disallowed-tools` 在 agent-runtime 拿到清单后按实例策略过滤。其余运行选项只使用提交接口的显式字段，缺省项由运行时补全。

设计里还有以下选项，当前创建会话或运行提交接口没有对应字段，暂不提供：`--fallback-model`、`--append-system-prompt`、`--thinking`、`--max-thinking-tokens`、`--agents`、`--max-turns`、`--max-budget-usd`、`--task-budget`、`--verbose`、`--include-partial-messages`、`--json-schema`、`--mcp-config`。其中 `--agent` 已按单值名称接入；`--agents` 的 Agent 定义集合没有对应字段。

运行结束时没有回复，以运行故障结束，退出码为 2；没有给出提示词或选项无效时以参数错误结束，退出码为 1。

## 执行前检查

Flag 组的帮助和版本在参数校验后直接分发。其余由 `CliPlugin` 执行的命令先触发 `CommandBeforeExecuteEvent`，事件标识为 `cmdline.before_execute`。订阅插件可以执行登录校验、确认操作等前置步骤。监听器通过 `args.console().write(...)` 写入并立即刷新提示。文本模式写到 stdout，JSON 模式写到 stderr，方便调用方继续从 stdout 读取单个结构化结果。

检查通过时，监听器通过 `next.run(args)` 将同一次调用交给后续监听器。没有监听器终止执行时，CLI 默认继续。监听器可以返回 `BeforeExecuteDecision::abort("用户取消操作")`，原因必须含有非空白字符。CLI 随后输出原因、跳过命令分发，并通过 `AppExit` 请求以状态码 1 退出。JSON 错误码为 `cli.execution_aborted`。

`codeagent` 的服务启动参数（`--data-dir` 等）和已有运维子命令仍走现有流程。可通过 `codeagent serve --help` 查看 SDK 启动参数。Windows 开发命令及工作区验证方法见 [本地开发](local-development.md)。
