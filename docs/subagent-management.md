# 子代理定义管理：接口与实现说明

> 提供给 agent-loop 侧的对接说明。对应分支 `feat/subagent-extension`，提交 `2875d432`。
> 实现代码在 `crates/core/plugins/tools-and-extensions/subagent-management`，契约在
> `crates/core/contracts/subagent-management-contracts`。

## 1. 职责边界

子代理相关的能力分成两部分。本文描述的部分只管理**定义**；如何运行一个子代理由 agent-loop 侧负责。

| 子代理定义管理（本文） | agent-loop 侧 |
|---|---|
| 发现、解析和校验本地的定义文件 | 派发与执行子代理（同步、后台、继承型） |
| 提供内置子代理 | 按定义裁剪工具，应用权限模式和模型覆盖 |
| 同名定义的裁决 | 嵌套深度与并发控制 |
| 创建、修改、删除本地定义文件 | 任务状态、通知、终止与恢复 |
| 提供查询接口（进程内 Service 和 HTTP） | 把子代理清单提供给模型 |

定义里的行为字段（`tools`、`permissionMode`、`model` 等）由定义管理一侧**解析、校验并原样提供**，它们的含义由 agent-loop 侧解释和执行。

依赖方向是单向的：定义管理不依赖 agent 运行时，不注册工具，也不访问会话。

## 2. 进程内接口

这是 agent-loop 侧对接的主要方式。

### 2.1 依赖与装配

- 依赖的 crate：`subagent-management-contracts`（在根 `Cargo.toml` 里声明为 workspace 依赖，写 `workspace = true`）。
- Service 名：`codeagent.subagent.catalog`，类型是 `SubagentCatalogService`。
- 服务由 `subagent_management` 插件在 bootstrap 启动时挂载并发布。

在插件的 `inject` 里声明依赖，在 `apply` 里取得服务：

```rust
use cordis_plugin_sdk::{InjectSpec, PluginRunContext};
use subagent_management_contracts::SubagentCatalogService;

fn inject(&self, _: &()) -> InjectSpec {
    InjectSpec::none().require::<SubagentCatalogService>()
}

async fn apply(&self, context: PluginRunContext, _: &()) -> Result<(), std::io::Error> {
    let catalog = context
        .service_snapshot::<SubagentCatalogService>()
        .map_err(|error| std::io::Error::other(error))?
        .map(|arc| (*arc).clone());
    // ...
    Ok(())
}
```

对话运行时可能在模型服务上线之后重新挂载。如果要保存这个句柄，每次挂载时都要重新获取。

### 2.2 数据类型

**`AgentDefinition`**：一份子代理定义。

| 字段 | 类型 | 说明 |
|---|---|---|
| `name` | `String` | 唯一标识 |
| `description` | `String` | 用途说明，模型据此判断何时委托任务 |
| `source` | `AgentSource` | 来源：`Builtin`、`Plugin`、`Project`、`User` |
| `path` | `String` | 定义文件的位置，仅供展示，分隔符已统一成正斜杠，不能当文件路径使用。内置定义是空字符串 |
| `system_prompt` | `String` | 系统提示 |
| `config` | `AgentConfig` | 见下表 |

**`AgentConfig`**：定义里声明的行为字段。字段的取值已经过格式校验；定义里写了无效取值的字段按未声明处理。

| 字段 | 类型 | 未声明时 | 说明 |
|---|---|---|---|
| `mode` | `AgentMode` | `Subagent` | `Subagent`、`Primary`、`All` |
| `tools` | `Option<Vec<String>>` | `None`，继承全部工具 | 可用工具的白名单，条目原样保留，例如 `Bash(git *)` |
| `disallowed_tools` | `Vec<String>` | 空 | 从继承或声明的工具中排除的工具 |
| `model` | `Option<String>` | `None` | 模型标识，`inherit` 表示继承父级 |
| `effort` | `Option<AgentEffort>` | `None` | `Low`、`Medium`、`High`、`Max`、`Xhigh` 或 `Level(u32)` |
| `max_turns` | `Option<u32>` | `None`，不限制 | 停止前的最大轮数 |
| `memory` | `Option<AgentMemory>` | `None` | `User`、`Project`、`Local` |
| `permission_mode` | `Option<AgentPermissionMode>` | `None`，继承父级 | `Default`、`Plan`、`AcceptEdits`、`DontAsk`、`BypassPermissions`、`Auto` |
| `skills` | `Vec<String>` | 空 | 启动时预加载的技能名称 |
| `mcp_servers` | `Vec<AgentMcpServer>` | 空 | `Named(String)` 按名称引用，`Inline(Map)` 是内联定义 |
| `hooks` | `BTreeMap<String, Value>` | 空 | 键是事件名，值保持定义里的原样 |
| `background` | `bool` | `false` | 是否始终作为后台任务运行 |
| `isolation` | `Option<AgentIsolation>` | `None` | 目前只有 `Worktree` |
| `color` | `Option<String>` | `None` | 显示颜色 |
| `initial_prompt` | `Option<String>` | `None` | 作为主会话代理运行时的初始提示 |

### 2.3 方法

| 方法 | 说明 |
|---|---|
| `list()` | 返回同名裁决后的全部定义，按名称排序 |
| `get(name)` | 按名称查找定义，返回同名裁决后的胜出者 |
| `create(source, name, fields)` | 在指定来源的目录里新建定义 |
| `update(source, name, fields)` | 修改指定来源目录里的定义，只改写 `fields` 里给出的字段 |
| `remove(source, name)` | 删除指定来源目录里的定义文件 |
| `register_provider(provider)` | 接入另一个定义来源，返回的句柄被丢弃时自动注销 |

这些方法都是同步的，其中 `list` 和 `get` 每次都会扫描定义文件。不要在异步执行线程上直接调用它们，放在阻塞线程池里执行。

**`AgentFields`** 用于 `create` 和 `update`。`None` 表示不写入这个字段；工具、模型和颜色用空值表示清空。

| 字段 | 说明 |
|---|---|
| `description` | 用途说明，新建时必须给出 |
| `system_prompt` | 系统提示，新建时必须给出 |
| `tools` | 工具白名单。空列表和只含 `*` 的列表都表示不限制工具 |
| `model` | 模型标识 |
| `color` | 显示颜色 |

写接口只能写入这五个字段。定义文件里的其他行为字段目前只能通过直接编辑文件设置。

### 2.4 错误

方法通过 `AgentCatalogError` 返回错误，错误信息不包含文件内容。

| 变体 | 含义 |
|---|---|
| `NotFound` | 没有这个名称的定义 |
| `Invalid` | 名称或字段不合法，例如名称含大写字母、系统提示为空 |
| `Conflict` | 新建时，该目录里已有同名定义或同名文件，或者名称与内置定义相同 |
| `Unsupported` | 这个来源不支持该操作，例如修改内置定义，或者请求了没有对应目录的来源 |
| `Unavailable` | 存储不可用，例如目录无法写入 |

### 2.5 行为保证

- **同名裁决。** 来源的优先级是内置 > 插件 > 项目级 > 用户级。与内置定义同名的文件永远不会生效。
- **实时反映文件变化。** 每次查询都重新扫描目录，文件的新增、修改和删除不需要重启服务。
- **损坏的文件被跳过。** 无法解析的文件不会出现在结果里，也不影响其他定义。
- **内置定义只读。** 对内置来源的写操作返回 `Unsupported`。
- **写操作不做同名裁决。** 修改或删除用户级的定义，不会碰到项目级的同名定义。
- **创建不覆盖已有的内容。**
- **修改保留文件里其余的内容。** 只替换被修改的字段，注释、键的顺序和其他字段都原样保留。

### 2.6 模型如何得知可用的子代理

派发子代理的工具不在说明里列出可用的子代理。模型是通过上下文得知的：扩展上下文插件（`extension_context`）在每次请求里注入一段清单，内容是子代理的名称和描述，以及怎样委托的说明。

清单直接取自本目录的 `list()`，所以规则与接口一致：

- 内置、插件、项目级和用户级的定义都在清单里；同名时只有裁决后胜出的一个出现。
- `mode` 为 `primary` 的定义不能作为子代理派发，不列出。
- 名称原样列出，派发时按名称精确查找，区分大小写。
- 每条描述最多 250 个字符，整段清单的总长度不超过 4000 个字符。
- 清单在每次组装请求时重新生成。定义文件的变化、插件的启停都在下一轮请求里生效。

扩展上下文插件把子代理目录作为可选依赖：目录没有挂载时，它不注入这一段。

### 2.7 定义的系统提示和技能怎样到达模型

派发层把一份定义整理成实例配置，运行时在每次循环开始之前用通知事件 `agent-runtime/agent.loop_start` 把它发给订阅方，由订阅方自行处理其中的字段。目前有三个字段由我们这边的插件处理：

- **系统提示**：扩展上下文插件订阅这个事件，把实例配置里的系统提示作为一段上下文内容注入这个会话的每次请求，排在各段清单之前。只有带定义的代理才有这一段，普通的主会话不受影响。这是一种过渡做法：按设计它应当由上下文管理用作子会话真正的系统提示，那个模块接入之后应当停用这里的注入，避免同一段内容出现两次。
- **`skills`**：扩展上下文插件在代理开始时载入定义列出的技能，把正文注入这个会话的每次请求。每一项只载入一次；名称不存在或者当前不能载入的技能静默忽略。系统提示最多 16000 个字符，每个技能的正文最多 12000 个字符，全部技能正文合计不超过 32000 个字符。
- **`mcpServers`**：MCP 客户端订阅这个事件。定义里内联写出的服务器登记为只在运行时保存的服务器，代理关闭时移除，名称是 `agent:<代理类型>:<会话的哈希>-<序号>`。按名称引用的服务器不改变连接状态。详见 MCP 的说明。

两个字段有限制：

- 内联服务器只为用户级、内置和插件来源的定义登记。项目级的定义可能来自克隆下来的代码仓库，直接启动其中声明的命令会绕过项目 `.mcp.json` 的审批。
- 内联服务器的工具登记给整个进程使用，代理运行期间同一进程里的其他会话也能看到这些工具。

### 2.8 用户用 `@` 指定子代理

TUI 在用户选中一个子代理后，往输入框里插入 `@"名称 (agent)"`，然后把整条输入作为普通提示词提交。这种写法表示用户明确要求把这个任务交给该子代理，所以它是一次确定的调用，不由模型决定是否派发：

- 扩展上下文插件在上下文管理组装请求时（`post/context` 决策）读取用户这次的输入，这时输入已经写进会话。
- 输入里恰好有一个可以派发的子代理引用，并且引用之外还有内容时，其余的内容作为任务，通过派发服务 `codeagent.agent.subagent`（由 `subagent` 插件发布）直接派发给它。一条用户消息只派发一次。
- 派发请求带上这个会话的工作目录，子代理在同一个目录里工作。派发模块在没有收到目录时把子会话建在服务进程的工作目录里，不会跟随发起调用的会话；TUI 共用的服务进程在它自己的数据目录里运行，子代理在那里会去探索别处的代码仓（问题 #92）。
- 运行方式由派发模块按定义决定：定义没有声明后台运行时同步执行，子代理结束后结果回到这次请求，由模型转述给用户；声明了后台运行时按后台任务处理。
- 派发这一步不再请求批准，因为子代理是用户指定的。子代理内部的工具调用照常审批。
- 只识别 TUI 插入的写法。用户自己输入的 `@名称` 可能是在引用文件，不处理。

有引用但不能直接派发时不派发，由扩展上下文插件把情况告诉模型：

| 情况 | 模型应当怎样回应 |
|---|---|
| 名称不存在，或者不能作为子代理派发 | 直接告诉用户这个名称不可用，不换成别的子代理 |
| 只写了引用，没有说明任务 | 询问用户要让这个子代理做什么 |
| 一次指定了多个子代理 | 按用户的要求为每一项任务调用派发工具 |

同步执行的结果转述给模型时最多 12000 个字符。只处理主会话；一个会话是不是主会话，由运行时在代理开始运行时报告（`agent-runtime/agent.loop_start`）。详细说明见扩展上下文插件的 README。

## 3. HTTP 接口

服务端通过下列接口暴露同样的能力，供 TUI 或其他客户端使用。写接口要求 write 作用域的 token。

| 方法与路径 | 说明 | 失败时的状态码 |
|---|---|---|
| `GET /api/v1/agent`、`GET /api/v2/agent` | 列表 | 401 |
| `GET /api/v2/agent/{agentId}/detail` | 详情 | 401、404 |
| `POST /api/v2/agent/create` | 新建定义 | 400、409 |
| `POST /api/v2/agent/update` | 修改定义 | 400、404 |
| `POST /api/v2/agent/delete` | 删除定义 | 400、404 |

列表返回数组，每一项的主要字段：

```json
{
  "name": "code-reviewer",
  "description": "审查代码变更",
  "mode": "subagent",
  "source": "projectSettings",
  "tools": ["Read", "Grep"],
  "model": { "providerID": "provider-a", "modelID": "model-x" },
  "steps": 30,
  "permissionMode": "plan",
  "color": "blue"
}
```

- `source` 的取值是 `built-in`、`plugin`、`projectSettings`、`userSettings`。
- `model` 由定义里的字符串拆出：`provider/model` 形式拆成两个字段，其余情况整个字符串作为 `modelID`，`providerID` 为空。
- `steps` 对应定义里的 `maxTurns`。
- 没有声明的字段在响应里省略。

列表和详情接受查询参数 `directory`，它是一个工作目录。给出时，项目级定义取自这个目录下的 `.cac/agents`；省略时取服务的工作目录。内置、插件和用户级的定义与这个目录无关，始终返回。`workspace` 无法解析成目录：只给出它而没有给出 `directory` 时返回 400，两者都给出时以 `directory` 为准。查询参数 `include_all` 在接口契约里没有说明含义，目前不使用它。

详情在上述字段之外还返回 `systemPrompt`、`filePath`、`baseDir`、`hooks`、`disallowedTools`、`effort`、`isolation`、`initialPrompt`、`mcpServers` 和 `resolvedTools`。

写接口的请求体：

| 接口 | 请求体字段 |
|---|---|
| 创建 | `agentType`、`description`、`systemPrompt` 必填；`tools`、`model`、`color`、`scope`、`directory`、`workspace` 可选，`scope` 省略时为 `user` |
| 修改 | `agentType`、`source` 必填；`description`、`systemPrompt`、`tools`、`model`、`color`、`directory`、`workspace` 可选 |
| 删除 | `agentType`、`source` 必填；查询参数 `directory`、`workspace` 可选 |

三个写接口都返回 `{ success, agentType, filePath }`。删除接口另外返回 `fileDeleted`、`scope` 等字段。

写接口只支持用户级和项目级两个作用域。项目级目录取自请求里的 `directory`：省略时是服务的工作目录，给出时就是那个工作目录，定义写在它的 `.cac/agents` 下。用户级与目录无关。只给出 `workspace` 而没有给出 `directory` 时返回 400，两者都给出时以 `directory` 为准。

## 4. 定义文件

每个子代理是一个 Markdown 文件，frontmatter 声明名称和行为字段，后面的正文是系统提示。

```markdown
---
name: code-reviewer
description: 审查代码变更并输出分级问题清单
tools: [Read, Grep]
disallowedTools: [Edit, Write]
model: inherit
effort: high
maxTurns: 30
permissionMode: plan
---
你是一名代码审查代理。先确认变更范围，只报告有证据的问题。
```

定义文件放在两个位置：

| 位置 | 来源 | 说明 |
|---|---|---|
| `~/.cac/agents/<名称>.md` | 用户级 | 所有项目可用 |
| `<工作目录>/.cac/agents/<名称>.md` | 项目级 | 可以提交到版本库 |

插件也可以携带子代理。插件管理把每个启用的插件登记为目录的一个来源，来源是 `Plugin`。名称是 `插件名:名称`，前缀由插件管理加上，定义文件里的 `name` 仍然只能使用小写字母、数字和连字符。因此插件的子代理不会与同名的本地子代理冲突，派发时要带上插件名。插件停用或卸载后，它的子代理随之消失。项目级的插件实例只在它的项目与服务的工作目录一致时提供子代理。

### 4.1 字段与解析规则

| 字段 | 接受的写法 | 无效取值的处理 |
|---|---|---|
| `name` | 必填。1 到 64 个字符，只能包含小写字母、数字和连字符 | 类型不对时整份定义无效；缺少 `name` 的文件不是定义，会被忽略 |
| `description` | 字符串 | 缺失或为空时使用 `name`；类型不对时整份定义无效 |
| 系统提示 | frontmatter 之后的正文 | 为空时整份定义无效 |
| `mode` | `subagent`、`primary`、`all` | 按未声明处理，即 `subagent` |
| `tools` | 字符串（逗号分隔）、字符串列表，或“工具名到开关”的映射。列表里的 `*` 表示全部工具，与不声明这个字段相同 | 按未声明处理。映射里取值为 `false` 的工具转入 `disallowedTools` |
| `disallowedTools` | 字符串或字符串列表 | 按未声明处理 |
| `model`、`color`、`initialPrompt` | 字符串 | 按未声明处理 |
| `effort` | `low`、`medium`、`high`、`max`、`xhigh` 或正整数 | 按未声明处理 |
| `maxTurns` | 正整数 | 按未声明处理 |
| `memory` | `user`、`project`、`local` | 按未声明处理 |
| `permissionMode` | `default`、`plan`、`acceptEdits`、`dontAsk`、`bypassPermissions`、`auto`、`bubble` | 按未声明处理。`bubble` 只在定义里有效，含义见下 |
| `skills` | 字符串或字符串列表 | 按未声明处理 |
| `mcpServers` | 字符串或映射组成的列表，也可以是“名称到配置”的映射 | 类型不对的条目被丢弃 |
| `hooks` | 映射，键是事件名 | 按未声明处理 |
| `background` | `true` 或 `false` | 按未声明处理，即 `false` |
| `isolation` | `worktree` | 按未声明处理 |

每个文件最大 64 KiB。只读取目录下直接的 `.md` 文件，子目录、其他扩展名的文件和符号链接不会被读取。

`permissionMode: bubble` 是定义层面的派发语义，不是第七种会话权限模式：子代理沿用调用方会话当前的权限模式运行（与不声明 `permissionMode` 一样继承），它提出的询问照常冒泡到父会话等待答复，不按"无人值守"改成拒绝。会话权限模式、创建会话参数与派发覆盖仍然只认六种模式，`bubble` 也不能作为派发覆盖；它只在定义面出现。

## 5. 内置子代理

内置子代理是进程内的常量定义，来源为 `Builtin`，只读。

| 名称 | 工具范围 | 其他设置 |
|---|---|---|
| `general-purpose` | 不限制 | 无 |
| `Explore` | 禁用 `Agent`、`Edit`、`Write`、`NotebookEdit`、`ExitPlanMode` | 无 |
| `Plan` | 与 `Explore` 相同 | 无 |
| `statusline-setup` | 只允许 `Read`、`Edit` | 无 |
| `codeagent-guide` | 只允许 `Read`、`Grep`、`Glob`、`Bash` | 权限模式 `dontAsk` |
| `verification` | 禁用 `Agent`、`Edit`、`Write`、`NotebookEdit` | 默认后台运行，颜色 `red`，模型 `inherit` |

`general-purpose`、`Explore`、`Plan` 始终提供；`statusline-setup` 和 `codeagent-guide` 只在非 SDK 入口提供；`verification` 由配置打开，默认不提供。

## 6. 当前的限制和需要对齐的事项

- **内置子代理的工具名已经换成运行时实际注册的名称。** 设计文档里 `codeagent-guide` 使用的知识库检索工具（`VEDA_KNOWLEDGE_SEARCH`）在当前运行时没有对应项，没有列入；它现在使用读取和搜索文件的工具，提示词相应改为有知识检索工具时才先用它。
- **定义里声明的工具没有与运行时的工具目录比对。** 详情接口的 `resolvedTools` 只列出声明的工具，`invalidTools` 始终为空。某个工具对子代理是否可用，取决于执行时的权限和工具范围。
- **权限模式的继承规则由 agent-loop 侧执行。** 例如父级是 `bypassPermissions` 时子代理声明的权限模式不生效，这类规则没有在定义管理里实现。`bubble` 同理：定义管理只把它解析为定义字段，继承调用方模式与"询问冒泡、不改写成拒绝"的执行语义在子代理派发插件里。
- **内置子代理没有别名。** 设计文档没有为内置子代理定义别名，调用方使用清单里的名称。
- **模型通过上下文得知可用的子代理，见 2.6。** 派发工具的说明里仍然没有清单。如果 agent-loop 侧以后把清单写进工具的说明，需要与上下文里的这一段去重。
- **清单文字里提到的工具名 `Agent` 是协同插件注册的派发工具。** 那个工具改名时，清单开头的说明要跟着改。
- **系统提示目前作为上下文内容注入，不是真正的系统提示。** 见 2.7。
- **仍然没有执行方的字段：** `hooks`（钩子模块需要订阅 `agent-runtime/agent.loop_start`）、`memory`（记忆模块需要订阅这个事件）、`effort` 在没有声明具体模型时被忽略、`initialPrompt` 的使用规则还没有明确。`hooks` 和 `memory` 的取值已经随实例配置发布，等待对应的模块处理。
- **还没有实现的来源和作用域：** 兼容目录（如 `.claude/agents`）、JSON 格式的定义、`local` 和 `additional` 作用域，以及市场安装 `agent.add`。前四项在设计文档里只有用途说明：兼容目录和内置子代理的开关没有给出配置项的名称，JSON 定义没有给出文件格式，`local` 和 `additional` 没有给出目录的位置，需要先确定这些内容。市场安装等待市场功能。
