# MCP 客户端：接口与实现说明

> 对应分支 `feat/mcp-extension`。实现代码在 `crates/core/plugins/tools-and-extensions/mcp`，
> 契约在 `crates/core/contracts/mcp-contracts`，HTTP 边界在
> `crates/core/plugins/tools-and-extensions/mcp/src/http/mod.rs`。
> 设计依据是设计仓的《详细设计-内核-工具与扩展-Agent通用扩展-MCP》。

## 1. 职责边界

本插件让模型可以使用 MCP 服务器提供的工具，并回答“有哪些 MCP 服务器、它们连接了没有、
提供了哪些工具”。

| 本插件负责 | 不属于本插件 |
|---|---|
| 读取各个作用域里的服务器配置并合并 | 决定哪些工具进入模型的上下文、按需加载与搜索 |
| 按决策链判断一台服务器是否应当连接 | MCP 服务器的安装市场 |
| 建立连接、取得工具清单、转发调用 | 在本进程里充当 MCP 服务器（`codeagent mcp serve`） |
| 把工具登记到工具运行时，调用时转回服务器 | 工具调用的审批与权限判定 |
| 添加、移除、连接、断开的管理入口 | 子代理或单个会话专用的 MCP 服务器 |
| 登记服务器的问询并转交答复，提供问询前后的两个挂点和 `mcp_tool` 型 Hook 的执行入口 | 问询的界面呈现；在挂点上执行声明式 Hook |

依赖方向是单向的：本插件不依赖对话运行时或会话，只依赖工具运行时和配置插件。
stdio 服务器的进程由宿主启动（见 4.4 节），插件只使用它的输入输出流。

## 2. 进程内接口

### 2.1 依赖与装配

- 依赖的 crate：`mcp-contracts`（根 `Cargo.toml` 里已声明为 workspace 依赖，写 `workspace = true`）。
- Service 名：`codeagent.mcp`，类型是 `McpService`。
- 服务由 `mcp` 插件在 bootstrap 启动时挂载并发布。插件把工具运行时声明为硬依赖，
  工具运行时发布之前，插件不发布自己的服务。

在插件的 `inject` 里声明依赖，在 `apply` 里取得服务：

```rust
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext};
use mcp_contracts::McpService;

fn inject(&self, _: &()) -> InjectSpec {
    InjectSpec::none().require::<McpService>()
}

async fn apply(&self, context: PluginRunContext, _: &()) -> Result<(), std::io::Error> {
    let mcp = context
        .service_snapshot::<McpService>()
        .map_err(std::io::Error::other)?
        .map(|arc| (*arc).clone());
    // ...
    Ok(())
}
```

`McpService` 是可以克隆的句柄，请求经消息交给插件里的一个任务处理；插件退役后，
句柄上的调用返回 `McpError::Unavailable`。

### 2.2 数据类型

**`McpServerStatus`**：一台服务器当前的情况。

| 字段 | 类型 | 说明 |
|---|---|---|
| `name` | `String` | 服务器名 |
| `state` | `McpServerState` | `Connected`、`Disabled`、`Failed`、`NeedsAuth`、`Pending` |
| `error` | `Option<String>` | 没有连接上的原因；已连接时为空 |
| `scope` | `McpScope` | 生效配置所在的作用域 |
| `transport` | `Option<McpTransport>` | `Stdio`、`Http`、`Sse`；配置无法解析时为空 |
| `config_path` | `Option<String>` | 配置文件的展示路径，分隔符已统一成正斜杠；运行时登记的服务器为空 |
| `tools` | `Vec<McpToolInfo>` | 连接后取得的工具，按工具名排序 |
| `authenticated` | `Option<bool>` | 远端服务器是否带有凭据；本地子进程为空 |

`Disabled` 表示没有连接且没有出错：被用户停用、等待项目审批、被策略拒绝、尚未连接，
或者正在连接。界面需要区分这些情况时看 `error`。

**`McpToolInfo`**：服务器提供的一个工具。

| 字段 | 类型 | 说明 |
|---|---|---|
| `server` | `String` | 提供这个工具的服务器 |
| `name` | `String` | 服务器给出的工具名 |
| `description` | `String` | 说明；服务器没有给出时为空字符串 |
| `input_schema` | `serde_json::Value` | 参数定义，是服务器给出的原始定义 |
| `read_only` | `bool` | 服务器的 `readOnlyHint` 为真 |

**`McpToolResult`**：一次调用的结果。`content` 是返回的内容，`structured` 是服务器按输出
结构给出的结果，`is_error` 表示服务器把这次调用报告为失败。

### 2.3 方法

| 方法 | 说明 |
|---|---|
| `servers()` | 重新读取配置，返回每台服务器的状态，按名称排序 |
| `add(request)` | 写入一台服务器的配置并连接它 |
| `remove(name, scope)` | 移除配置并断开连接；`scope` 为空时移除生效的那一个 |
| `connect(name)` | 启用并连接（或重新连接）一台服务器 |
| `disconnect(name)` | 断开连接并把它记为停用 |
| `disconnect_all()` | 断开全部已连接的服务器，不改动停用列表 |
| `tools()` | 已连接的服务器提供的全部工具 |
| `call_tool(server, tool, arguments)` | 调用工具，`arguments` 必须是 JSON 对象 |
| `elicitations()` | 当前等待答复的问询 |
| `reply_elicitation(server, id, action, content)` | 答复一条问询；同意表单问询时，`content` 按服务器声明的格式校验，不符合时返回 `Invalid` |
| `connected_servers()` | 已连接的服务器和各自的工具数，同步返回，随连接状态更新；供组装请求的上下文时使用 |

连接失败不作为错误返回，而是体现在返回状态的 `state` 和 `error` 里。

`server.reload` 不经过 Service 槽：MCP 插件自己订阅 `server.reload.requested`，重新读取
配置并让作用域内的连接与之一致。重载的范围和结果见
[server-reload-participants.md](server-reload-participants.md)。

### 2.4 错误

| 变体 | 含义 | HTTP 状态码 |
|---|---|---|
| `NotFound` | 没有这个服务器 | 404 |
| `Invalid` | 名称或请求不合法 | 400 |
| `Unsupported` | 没有提供的能力，例如市场安装 | 400 |
| `Conflict` | 已有同名服务器而不允许覆盖，或者服务器没有连接 | 409 |
| `PermissionDenied` | 策略拒绝连接这台服务器 | 403 |
| `Unavailable` | 登记任务没有在运行 | 503 |
| `Io` | 配置文件无法读写 | 500 |
| `ToolNotFound` | 服务器没有提供这个工具 | 404 |
| `ToolCall` | 调用没有到达服务器，或者传输中断 | 500 |
| `Timeout` | 调用超过了允许的时间 | 504 |
| `Cancelled` | 操作被取消 | 499 |

错误信息里只有服务器名、工具名和失败原因，不包含配置内容。

### 2.5 供声明式 Hook 使用的接入点

类型都定义在 `mcp-contracts` 的 `hooks` 模块。MCP 客户端只提供挂点；解析 Hook 的配置、
匹配条件和执行方式属于 hook 模块，它为这些事件注册监听方。

| 接入点 | 说明 |
|---|---|
| `ElicitationWaterfall`（事件名 `mcp.elicitation`） | 服务器向用户发起问询之后、交给用户之前触发，入参是 `ElicitationArgs`。监听方返回决定（`ElicitationDecision`，含答复方式和填写的内容）时，MCP 客户端直接用它答复服务器，不再交给用户；返回值为空表示没有 Hook 作出决定，问询照常交给用户 |
| `ElicitationResultWaterfall`（事件名 `mcp.elicitation_result`） | 用户答复之后、答复送回服务器之前触发，入参是 `ElicitationResultArgs`。waterfall 的结果就是最终送回服务器的答复；决定里没有填写内容时，沿用用户填写的内容 |
| `McpToolHookExecutor`（Service 名 `codeagent.mcp.hooks`） | `mcp_tool` 型 Hook 通过 `execute(request)` 在服务器已有的连接上调用工具，不新建连接。服务器没有连接时立即返回 `ServerNotConnected`；配置里禁用的工具返回 `Denied`；服务器不提供的工具返回 `ToolNotFound`；超过 `deadline` 或被 `cancellation` 取消时分别返回 `Timeout` 和 `Cancelled` |

没有监听方时，问询的行为与不接 Hook 时相同。挂点本身无法运行（事件分发失败）时同样
如此，并记录一条警告。

`ElicitationArgs` 和 `ElicitationResultArgs` 里的 `session_id` 是尽力给出的：连接是整个
进程共用的，服务器发起问询时不带会话，MCP 客户端取这台服务器上正在执行的工具调用所属
的会话；同一时刻有多个会话在调用时取最近开始的那一个，没有调用在进行时为空。

### 2.6 通知事件

MCP 客户端发布三个对外通知事件：服务器向用户发起问询（elicitation）时的两个，以及一台
服务器的工具列表发生变化时的一个。类型都在 `mcp-contracts` 的 `events` 模块，带统一的
事件外层，来源是 `mcp`。

| 事件 | 触发时机 | 属性 |
|---|---|---|
| `ElicitationRequestedEvent`（事件名 `mcp/elicitation.requested`） | 问询登记之后、等待用户答复之前。声明式 Hook 直接作出答复的问询不发布这个事件 | `server_name`、`elicitation_id`、`mode`（`form` 或 `url`）、`message`，以及表单模式的 `requested_schema` 或网址模式的 `url` |
| `ElicitationCompletedEvent`（事件名 `mcp/elicitation.completed`） | 问询有了结果：用户答复、超时，或者服务器在得到答复之前断开 | `server_name`、`elicitation_id`、`outcome`（`accept`、`decline`、`cancel` 或 `timeout`），同意时带有 `content` |
| `ToolsChangedEvent`（事件名 `mcp/tools.changed`） | 一台服务器提供的工具列表发生了变化：连接成功、工具可以调用之后（包括添加后的自动连接、显式连接和重新加载时的连接）；服务器通知工具列表有了变化，并且重新取得的清单与原来的不同；连接断开或者服务器被移除，工具随之注销 | `server_name`、`tool_count`（变化后的工具数量，工具被移除时为 0） |

- **标识**：每条问询都有一个标识。网址模式下它是服务器给出的 `elicitationId`；表单
  模式的请求不带标识，由 MCP 客户端生成。客户端通过 `mcp.elicitation.reply` 答复时带上它。
- **归属**：问询事件属于发起这次工具调用的会话，取法与 2.5 节的 `session_id` 相同；取不到
  会话时归属服务的工作目录。工具列表变化的事件不属于任何会话，总是归属服务的工作目录。
- **对外事件**：宿主把问询的两个事件转换成 SSE 事件 `mcp.elicitation_request` 和
  `mcp.elicitation_complete`，属性名是 `serverName`、`elicitationId`、`mode`、`message`、
  `requestedSchema`、`url`；把工具列表变化的事件转换成 `mcp.tools.changed`，属性只有
  `server`（服务器名）。
- **接收方**：问询事件按会话发送；没有会话的问询发给服务所在工作区里已经创建的各个会话。
  工具列表变化的事件直接发给订阅了这个工作区事件流的客户端，不要求先创建会话。
- **超时**：十分钟内没有人答复时问询结束，完成事件的结果是 `timeout`；送给服务器的
  答复按取消处理。
- **表单校验**：用户同意表单问询时，填写的内容按服务器声明的格式校验，包括必填项；
  字符串的取值范围、长度和 `email`、`uri`、`date`、`date-time` 格式；数值和整数的大小
  范围；布尔值；以及字符串组成的数组（多选）。不符合的答复返回 `Invalid`，问询继续
  等待修改后的答复。

## 3. HTTP 接口

路径沿用 `core-openapi` 里的契约。路由由 MCP 插件在激活时登记，所有接口都要求 Bearer
token：GET 接受 read 作用域，POST 和 DELETE 要求 write 作用域。令牌校验由宿主的访问
中间件统一完成，插件处理器只读取请求扩展里的调用者身份。

| 操作 | 方法与路径 | 版本 | 说明 |
|---|---|---|---|
| `mcp.status` | `GET /api/v1/mcp`、`GET /api/v2/mcp` | v1、v2 | 状态，返回“服务器名到详情”的对象 |
| `mcp.add` | `POST /api/v1/mcp`、`POST /api/v2/mcp` | v1、v2 | 添加并连接 |
| `mcp.remove` | `DELETE /api/v1/mcp/{name}`、`DELETE /api/v2/mcp/{name}` | v1、v2 | 移除 |
| `mcp.connect` | `POST /api/v1/mcp/{name}/connect`、`POST /api/v2/mcp/{name}/connect` | v1、v2 | 连接；v1 返回布尔值，v2 返回完整状态 |
| `mcp.disconnect` | `POST /api/v1/mcp/{name}/disconnect`、`POST /api/v2/mcp/{name}/disconnect` | v1、v2 | 断开；v1 返回布尔值，v2 返回完整状态 |
| `mcp.kill` | `POST /api/v2/mcp/kill` | 仅 v2 | 断开全部，返回 `{ success, killed }` |
| `mcp.elicitation.reply` | `POST /api/v2/mcp/{name}/elicitation/reply` | 仅 v2 | 答复问询 |

- **v1 的布尔值**：连接时，已连接为 `true`；断开时，没有出错为 `true`。
- **问询不存在**：`mcp.elicitation.reply` 找不到匹配的问询时返回 200 和
  `{ "success": false, "message": "…" }`，这不是请求错误。同意表单问询而填写的内容不符合
  服务器声明的格式时返回 400，问询继续等待。
- **问询事件**：客户端从事件流接收 `mcp.elicitation_request`，用事件里的 `elicitationId`
  调用答复接口，再从 `mcp.elicitation_complete` 得知问询已经结束（见 2.6 节）。
- **工具列表变化的事件**：`mcp.add` 连接成功、`mcp.connect` 连接成功、`mcp.disconnect`
  断开之后，事件流里各有一条 `mcp.tools.changed`，属性 `server` 是这台服务器的名称。
  客户端收到后重新获取状态或工具列表。
- **目录参数**：请求里带了 `directory` 时，项目级的配置改从这个目录读取（见 4.1.1 节）。
  TUI 调用这些接口时会带上自己当前的工作目录，所以打开 `/mcp` 就能看到当前项目的
  服务器。`directory` 必须是存在的目录的绝对路径，否则不改变配置目录。`workspace`
  无法解析成目录，带了就返回 400。
- **响应里的配置**：`mcp.add` 的响应会带回配置，其中环境变量和请求头的值一律写成
  `***`，不返回原值。
- **静态路径段优先**：名为 `kill` 的服务器无法通过 v2 的移除路径访问，需要使用 v1 路径。

## 4. 配置

### 4.1 来源与优先级

| 来源 | 位置 | 作用域 |
|---|---|---|
| 用户级 | `~/.cac.json` 顶层的 `mcpServers` | `user` |
| 本地级 | `~/.cac.json` 里 `projects["工作目录"].mcpServers` | `local` |
| 项目级 | `<工作目录>/.mcp.json` 的 `mcpServers` | `project` |
| 运行时登记 | 内存，不写文件 | `dynamic` |

表里的“工作目录”是当前的配置目录：服务启动时是服务的工作目录，之后随客户端使用的
目录变化（见 4.1.1 节）。

同名的服务器只保留一个，优先级从高到低是：运行时登记、本地级、项目级、用户级。

用户级和本地级的条目、启停和策略列表都经过配置插件读写，由它负责校验、加锁、原子
写入和变更通知；只有项目级的 `.mcp.json` 由本插件自己读写。`~/.cac.json` 里还有其他
功能的字段，写入时只改动 MCP 的条目，其余内容保留。用户级放在这个文件的顶层，是为了
与重构前的产品兼容，已有的配置可以直接使用。

早期版本把本地级的条目写在 `<工作目录>/.cac/settings.local.json` 的 `mcpServers` 里。
插件启动时会把它们迁到新的位置，并从旧文件里移除这个字段；新位置里已有同名的服务器
时保留新位置的那一个。
某个来源里的条目无法解析时，它不会遮蔽其他来源里同名的有效条目；只有确实没有可用的
条目时，这台服务器才以“配置有误”的状态出现。

### 4.1.1 配置目录跟随客户端

服务进程的工作目录不一定是项目目录：TUI 共用的常驻服务就在它自己的数据目录下
运行，不会因为 TUI 在哪个目录下启动而改变。所以配置目录在两种情况下跟随客户端：

- **请求里带了 `directory`**：`mcp.status`、`mcp.add`、`mcp.remove`、`mcp.connect`、
  `mcp.disconnect` 收到带 `directory` 的请求时，先把配置目录换成这个目录，再处理
  请求。TUI 调用这些接口时都会带上自己当前的工作目录。
- **会话切换工作目录**：会话执行 `cd`、进入或退出隔离的 worktree 后，会话模块发布
  `session-management/session/cwd_change`，本插件订阅这个事件。

配置目录变化后，本插件让全部连接与新目录下的配置一致：

- 新目录里配置的服务器被连接；
- 只在旧目录里配置的服务器被断开，它们的工具随之注销；
- 用户级和运行时登记的服务器不受影响，配置没有变化的不会重新连接；
- 之后 `mcp.add` 写入的项目级配置落在新的目录里，新启动的 stdio 服务器也以新的目录
  为工作目录。

连接和断开各发布一条 `mcp.tools.changed` 事件（见 2.6 节）。

两点限制：

- **连接是整个进程共用的**，所以更换配置目录对全部会话生效，以最近一次切换的目录为准。
  不同客户端同时在不同目录下工作时，只有最近切换的那个目录里的项目级服务器会被连接。
- **连接在后台建立**：切换目录后立即返回的状态里，新连接的服务器可能还在连接中，这
  时显示为未启用、没有提示；启动较慢的服务器最长可持续 60 秒，之后显示为失败。
- **不受信任的目录里，项目级和项目本地的服务器不自动连接**，因为它们会启动本机的
  进程。它们出现在状态里，等待用户用 `mcp.connect` 显式连接；连接后在下一次重载时
  保持连接。信任状态只在会话切换目录的事件里提供，接口请求里的目录按受信任处理。

### 4.2 条目的字段

```json
{
  "mcpServers": {
    "filesystem": {
      "type": "stdio",
      "command": "npx",
      "args": ["-y", "@modelcontextprotocol/server-filesystem", "."],
      "env": { "ROOT": "." },
      "timeout": 30000,
      "tools": [{ "name": "write_file", "enabled": false }]
    },
    "remote": {
      "type": "http",
      "url": "https://example.com/mcp",
      "headers": { "Authorization": "Bearer …" }
    }
  }
}
```

| 字段 | 适用传输 | 说明 |
|---|---|---|
| `type` | stdio、http、sse | `stdio`、`http` 或 `sse`。条目里有 `command` 时可以省略，按 `stdio` 处理 |
| `command`、`args`、`env` | `stdio` | 启动命令必填；子进程的工作目录是服务的工作目录 |
| `url`、`headers` | `http`、`sse` | 地址必填 |
| `timeout` | 全部 | 单次工具调用允许的毫秒数，缺省为 300000。建立连接的握手最多等待 60 秒，不随这个字段变化 |
| `enabled` | 全部 | 写成 `false` 的条目只有出现在 `enabledMcpServers` 里才会连接 |
| `tools` | 全部 | 对单个工具的覆盖：`enabled: false` 不把该工具提供给模型，`description` 替换说明 |
| `oauth` | `http`、`sse` | 声明之后，在没有请求头凭据的情况下服务器显示为“需要认证”，不会尝试连接 |

### 4.3 是否连接

一台服务器要连接，需要依次通过以下检查：

1. **策略**：出现在 `deniedMcpServers` 里的一律不连接；`allowedMcpServers` 非空时，
   只有名单内的服务器可以连接。名单里可以写服务器名、启动命令或端点地址。
2. **项目审批**：项目级的服务器默认批准。`enableAllProjectMcpServers` 为 `false` 时，
   只有出现在 `enabledMcpjsonServers` 里的才连接，其余显示为“等待审批”；
   出现在 `disabledMcpjsonServers` 里的视为已拒绝。
3. **启停状态**：出现在 `disabledMcpServers` 里的不连接。

这些列表都写在设置文件里。用户显式连接一台服务器（`mcp.connect`）表示启用它：停用的
从停用列表里移除，等待审批的记为已批准。被策略拒绝的服务器不能通过这一步启用。

断开一台服务器（`mcp.disconnect`）同时表示停用，下次启动时不再自动连接；
`mcp.kill` 只回收连接，不改动停用列表。

### 4.4 stdio 服务器的进程

工具与扩展域的插件不直接创建进程（由 `scripts/check_plugin_boundaries.py` 检查并
禁止 `std::process`、`tokio::process`），而子进程执行器原有的一次性批处理接口没有
保持打开的双向管道。`subprocess-contracts` 现在定义了长驻流式进程端口
`StreamingProcessLauncher`：启动、读取标准输出与标准错误、写入标准输入、等待退出
和终止。`local-subprocess-executor` 插件（`infrastructure` 域）实现该端口，并随
`SubprocessExecutorService` 一起发布；MCP 插件里的 `StreamingStdioLauncher` 基于这个
端口实现 `McpStdioLauncher`，负责把服务器配置解析成启动参数。

bootstrap 的 `mcp_stdio` 模块只保留一个装配别名：工具装配仍通过它取得启动器，但
进程的创建、管道和回收都在上述两个插件中完成。可执行文件仍由子进程执行器解析，
与其他工具使用同一条规则（Windows 上会找到 `npx.cmd` 这类脚本）。

连接结束时，插件关闭服务器的标准输入并等待它退出，三秒内没有退出就结束进程。
插件退役时没有机会走这一步，由进程随连接一起结束。进程树里的其他进程
（例如 `npx` 再启动的 `node`）目前不会被一并结束。

### 4.5 代理定义里内联声明的服务器

子代理定义的 `mcpServers` 字段可以按名称引用已经配置的服务器，也可以直接写出一台
服务器的配置。派发层把这些条目放进代理的实例配置，运行时在每次循环开始之前用通知
事件 `agent-runtime/agent.loop_start` 把实例配置发给订阅方。本插件订阅这个事件：

- **内联写出的服务器**：登记为运行时登记的服务器（作用域 `dynamic`，不写任何设置
  文件）并连接它。名称是 `agent:<代理类型>:<会话的哈希>-<序号>`，同一个进程里不会
  重名。配置的写法与 `.mcp.json` 里的条目相同，没有写 `type` 时按 `stdio` 处理。
- **按名称引用的服务器**：不改变它的连接状态。连接接口会把等待审批的服务器记为
  已批准，并把它从停用列表里移除，那是用户自己的决定。服务器已经连接时，它的工具
  照常可用。

代理实例关闭时（`agent-runtime/agent.disposed`），本插件移除为它登记的服务器。

两个限制：

- 内联服务器只为用户级、内置和插件来源的定义登记。项目级的定义可能来自克隆下来的
  代码仓库，直接启动其中声明的命令会绕过项目 `.mcp.json` 的审批。定义的来源查不到
  时（子代理目录没有挂载，或者主会话没有用 `agent` 参数指定定义）也不登记。
- 服务器的工具登记给整个进程使用。代理运行期间，同一进程里的其他会话也能看到这些
  工具。

## 5. 工具

已连接服务器的每个工具都登记到工具运行时，模型看到的名字是 `mcp__<服务器>__<工具>`。
名字超过 64 个字符时截断并附上稳定的后缀；与其他工具重名时改用带后缀的名字。

- **参数定义**：服务器给出的定义先投影到工具运行时支持的写法。不能表达的约束
  （例如 `minimum`、`default`、`pattern`）不带入，由服务器自己校验。
- **只读**：服务器的 `readOnlyHint` 为真时，工具登记为只读，可以与其他工具并行执行。
- **调用**：调用经插件转回服务器，单次最多等待配置里的 `timeout`，缺省五分钟。服务器
  报告的错误作为结果返回；没有到达服务器的调用是执行错误。
- **内容**：返回给模型的是文本。图片、音频等非文本内容不进入模型的上下文，结果里
  以一行说明代替。
- **上下文中的服务器清单**：每次请求的上下文里，在技能与命令清单之后列出已连接的
  MCP 服务器和各自的工具数，并说明它们的工具以 `mcp__<服务器>__` 开头。清单随连接
  状态变化，由扩展上下文插件生成；它只列出服务器的名称和工具数，工具的名称、说明和
  参数定义通过工具列表到达模型。宿主需要先挂载 MCP 插件，再挂载扩展上下文插件。

## 6. 当前的限制和需要对齐的事项

- **传输**：`stdio` 和 `http`（Streamable HTTP）可用。`sse` 的条目会被接受，但连接时
  报告失败，因为当前的协议库不再提供这种传输；是否自行实现需要与负责人确认。设计
  文档列出的 `ws`、`sse-ide`、`ws-ide`、`sdk`、`in-process` 没有提供。
- **配置字段**：设计文档里的 `authErrorPattern` 和 `headersHelper` 没有实现。需要认证的
  远端服务器目前通过 `oauth` 字段识别。
- **工具按需加载**：设计文档要求工具定义不在会话启动时全部交给模型，由模型通过
  `skill_search` 按需发现（工具元数据里的 `searchHint` 进入搜索索引），只有元数据里
  `alwaysLoad` 为真的工具预先加载。目前没有按这个方式实现：已连接服务器的全部工具都
  直接登记为普通工具，模型在每次请求里都能看到它们，并通过上下文中的服务器清单
  得知有哪些服务器。要做到按需加载，需要工具运行时
  和模型接入层支持“已登记、暂不下发”的工具；模型接入层的契约里有 `defer_loading`
  字段，但目前没有任何模块使用它。
- **市场**：`mcp.add` 的 `source="market"` 需要安装市场，目前返回 400。
- **会话级服务器**：`mcp.add` 的 `persist=false` 只把配置登记在内存里，连接是整个进程
  共用的，`sessionId` 不隔离不同会话登记的服务器。代理定义里内联声明的服务器
  （见 4.5）因此对同一进程里的其他会话也可见。
- **未读取的来源**：企业级和额外目录两个作用域没有接入。
- **状态里的配置**：`mcp.status` 的 `config` 和 `source` 两个字段暂不返回，`configPath`
  给出配置文件的位置。
- **未实现的机制**：启动时锁定服务器、工作区信任门、熔断与自动重连、认证透传、
  动态请求头、大输出落盘，以及 `codeagent mcp serve`。
- **问询**：服务器发起的问询会登记并等待答复，登记和结束时各发布一个通知事件（见
  2.6 节），答复的内容按服务器声明的格式校验。问询前后的两个挂点已经提供（见 2.5 节），
  把挂点映射到声明式 Hook 由 hook 模块完成。设计文档里还有几项没有实现：填写的内容不是
  标准的日期格式时用模型解析自然语言（需要模型调用接口）；网址模式的完成通知（协议库
  没有对应的类型）；工具调用返回需要网址引导的错误时自动重试，以及会话过期后重新连接
  （设计文档没有给出要匹配的错误特征）。问询和连接一样是整个进程共用的，不按会话隔离。
- **Hook 执行入口的权限**：`McpToolHookExecutor` 只检查服务器已经连接、工具没有被配置
  禁用。调用方（智能体）层面的工具允许和拒绝列表由工具运行时在模型的工具调用上检查，
  这个入口不经过工具运行时，所以不做这项检查。
