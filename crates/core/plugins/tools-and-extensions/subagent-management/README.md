# 子代理定义管理（Subagent Management）

CodeAgentCore 的子代理定义目录。本插件是 `tools-and-extensions` 下的一个 Cordis
L2，发布 `codeagent.subagent.catalog`。

## 边界

本插件只管理子代理的定义：

- 解析定义文件：YAML frontmatter 声明名称和行为字段，其后的正文是系统提示；
- 从用户级和项目级目录发现定义，并与内置定义合并去重；
- 在这两个目录里创建、修改和删除定义文件；
- 通过 Service 槽和 HTTP 接口提供上述能力。

以下**不属于**本插件，由消费定义的 agent 循环侧负责：派发与执行子代理、按定义
裁剪工具、应用权限模式与模型覆盖、嵌套深度与并发控制、任务状态与恢复。定义里的
行为字段（`tools`、`permissionMode`、`model` 等）在这里只被解析、校验和携带。

依赖方向是单向的：本插件不依赖 agent 运行时，不注册工具，也不触碰会话。

## Service

```rust
// 在插件的 apply 中：ctx 是 PluginRunContext。
let catalog = ctx.service_snapshot::<subagent_management_contracts::SubagentCatalogService>()?;
let agents = catalog.list()?;          // 同名裁决后的全部定义，按名称排序
let definition = catalog.get("reviewer")?;
```

| 方法 | 用途 |
|---|---|
| `list()` | 全部定义，按名称排序；同名时只返回优先级最高的来源 |
| `get(name)` | 按名称查找定义；不存在时返回 `NotFound` |
| `create(source, name, fields)` | 在指定来源的目录里新建一份定义；已有同名定义、同名文件或内置定义时返回 `Conflict` |
| `update(source, name, fields)` | 修改指定来源目录里的定义，只改写 `fields` 里给出的字段 |
| `remove(source, name)` | 删除指定来源目录里的定义文件；没有时返回 `NotFound` |
| `register_provider(provider)` | 接入另一个定义来源，返回的句柄 drop 时注销 |

写操作只作用于请求指定的来源目录，不做同名裁决：修改或删除用户级的定义不会
碰到项目级的同名定义。内置定义只读，对它的写操作返回 `Unsupported`。

## 定义文件

每个子代理是一个 Markdown 文件，放在下列目录之一：

- `~/.cac/agents/<name>.md`：用户级，所有项目可用
- `<项目>/.cac/agents/<name>.md`：项目级，可以提交到版本库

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

frontmatter 之后的正文就是系统提示。

| 规则 | 行为 |
|---|---|
| `name` | 必填；小写字母、数字和连字符，1 到 64 个字符 |
| `description` | 缺省时回退到 `name` |
| 系统提示为空、`name` 或 `description` 的类型不对 | 这份定义无效，记录原因后跳过 |
| 其他字段的取值无效 | 该字段按未声明处理，不拒绝整份定义 |
| 没有 `name` 的 Markdown | 不是子代理定义，静默跳过 |

来源优先级：内置定义优先于任何文件，项目级优先于用户级。同一目录里有两份文件
声明同一个名称时，按文件路径排序靠前的一份生效。目录在每次查询时重新扫描，
文件变化无需重启即可看到。子目录、其他扩展名的文件和符号链接不会被读取。

## 内置子代理

`general-purpose`、`Explore`、`Plan` 始终提供；`statusline-setup` 和
`codeagent-guide` 只在非 SDK 入口提供；`verification` 由特性开关控制。后两个条件
属于运行环境，由组合根通过 `BuiltinConfig` 给出。内置定义只读，不能被同名文件覆盖。

## HTTP 接口

| 请求 | 说明 |
|---|---|
| `GET /api/v1/agent`、`GET /api/v2/agent` | 列表 |
| `GET /api/v2/agent/{agentId}/detail` | 详情 |
| `POST /api/v2/agent/create` | 新建定义，默认写入用户级目录 |
| `POST /api/v2/agent/update` | 修改定义，只改写请求里给出的字段 |
| `POST /api/v2/agent/delete` | 删除指定来源目录里的定义文件 |

这些路由由本插件在激活时向 HTTP 服务登记，随代次退役。宿主鉴权中间件先于
路由执行，处理器只读取请求扩展里的 `RequestPrincipal`。

写接口的规则：

- 项目级目录取自请求里的 `directory`；没有给出时取服务的工作目录。
  `workspace` 无法解析成目录，只给出它而没有给出 `directory` 时返回 400。
  请求 `local`、`additional` 作用域时返回 400。
- 创建时名称不合法返回 400；已有同名定义或同名文件，或者名称与内置定义相同，
  返回 409，已有的内容不会被覆盖。
- 修改时，没有给出的字段保持原样；工具、模型和颜色用空值表示清空。文件头里
  没有被提到的键、注释和排版都保留。指定的目录里没有这份定义时返回 404。
- 写接口要求 write 作用域的 token。

## 当前范围

市场安装（`agent.add`）、JSON 格式的定义、插件来源、`local` 和 `additional`
作用域、兼容目录（`.claude/agents` 等）尚未实现；来源注册口（`AgentProvider`）
已为插件来源和兼容目录预留。
