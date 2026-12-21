# `server.reload`：五个业务模块的订阅与重载

`POST /api/v1|v2/server/reload` 的转发层和事件契约见
[server-reload-and-instance-dispose.md](server-reload-and-instance-dispose.md)。转发层只做
鉴权、参数归一化、事件派发和结果汇总，不实现任何类型的重载。本文说明技能、命令、
子代理、MCP 和插件管理五个插件怎样订阅 `server.reload.requested`，各自重载什么，
以及结果里的数字代表什么。

## 1. 订阅方式

五个插件都在 `apply` 里注册同一个事件的响应者，写法与 `session-controller` 订阅
`server.instance.dispose.requested` 相同：

```rust
context.on(Listener::<ReloadRequested>::responder(move |_, request| {
    async move {
        if request.target != ReloadType::Skills {
            return Ok(None); // 不属于本插件的类型，不作答
        }
        Ok(Some(ReloadPartResult { success, failed, errors }))
    }
}))?;
```

- 每次派发只针对一个 `target`。插件只处理自己拥有的类型，其余返回 `Ok(None)`。
- 业务上的失败写进 `ReloadPartResult`。回调返回错误只留给程序的缺陷，它会让转发层
  把整个类型记为失败。
- 监听句柄属于插件的代次，插件退役时随之撤销。
- 转发层使用 `Broadcast` 路由，插件作用域里的监听都能收到派发，不需要
  `ListenerOptions::global()`。

| 类型 | 插件 crate | 订阅所在的模块 | 实际重载的内容 |
|---|---|---|---|
| `skills` | `codeagent-plugin-skill-management` | `reload` | 技能的配置项、斜杠命令、重新扫描 |
| `commands` | `codeagent-plugin-skill-management` | `command/reload` | 斜杠命令、重新扫描、重新收集命令定义的钩子 |
| `agents` | `codeagent-plugin-subagent-management` | `reload` | 重新扫描定义目录 |
| `mcp` | `codeagent-plugin-mcp` | `reload` | 重新读取配置，让连接与之一致 |
| `plugins` | `codeagent-plugin-plugin-management` | `reload` | 重新读取安装记录，重新登记插件携带的组件 |
| `extensions` | 没有订阅者 | — | Rust 侧没有 TypeScript 扩展运行时 |

## 2. 结果的含义

每个类型的结果是 `{ success, failed, errors }`：

- `success`：重载之后可以使用的资产数量。
- `failed`：应当可用、但没能加载的条目数量。一个条目都没有时是 0，重载本身
  成功不算作一个成功数。
- `errors`：每个失败的条目一条，写作 `条目: 原因`。只有条目的名称和稳定的原因码
  （例如 `missing_frontmatter`），不包含它所在的路径。

## 3. 各类型的重载

### 3.1 技能、命令和子代理定义

这三个模块的文件型来源在每次查询时都会重新扫描，资产本身的增删改不需要重载就能
看到。重载做的是有延迟的两件事，并把扫描结果报告出来。

| 类型 | 重载时做的事 | `success` 统计 | `failed` 统计 |
|---|---|---|---|
| `skills` | 重新读取技能的配置项并应用（可见性覆盖、`skills.paths`、常驻名单、技能搜索的开关），同时让常驻名单的缓存失效；让斜杠命令注册表立即与目录对齐；重新扫描 | 基础来源里的技能数 | 没能加载的候选文件；读取或应用配置失败各计一次 |
| `commands` | 让斜杠命令注册表立即与目录对齐；重新扫描 | 基础来源里的命令数 | 没能加载的候选文件 |
| `agents` | 重新扫描 | 用户级和项目级目录里的定义数 | 没能加载的定义文件 |

- 基础来源指用户级、项目本地、扩展配置目录和项目级四层。插件携带的技能、命令和
  定义由 `plugins` 类型的重载负责，这里不重复计数；内置定义随程序发布，不参与统计。
- 同名的资产按目录的裁决只计一次。
- 平时斜杠命令由每秒一次的轮询同步，技能的配置项由配置模块的变更通知刷新；重载
  让两者立即生效。
- `scope` 不影响这三个类型的统计，重载总是处理全部基础来源；旧 CodeAgent 也只有
  MCP 按 `scope` 过滤。
- `directory` 用于技能和命令的项目级来源：给出时扫描 `<directory>/.cac` 下的资产。
  子代理定义的项目级目录固定取服务的工作目录。

扫描得到的数量由目录的服务提供：`SkillCatalogService::rescan_at`、
`CommandCatalogService::rescan_at` 和 `SubagentCatalogService::rescan`。文件型来源会
覆盖来源端口上的同名方法，把跳过的候选文件报告出来；其他来源使用默认实现，只统计
数量。

### 3.2 MCP

MCP 的配置在每次查询状态时都会重新读取，但连接只在启动时建立一次。重载让
`scope` 范围内的连接与当前的配置和策略一致：

- 配置里已经没有的服务器被断开，它登记的工具随之注销。
- 应当连接、但尚未连接，或者连接所用的配置已经变化的服务器重新连接；尚未连接
  包括上次连接失败、以及启动之后才写入配置的服务器。
- 应当连接、并且连接所用的配置没有变化的服务器保持不动，不重启进程。
- 不再应当连接的服务器（被停用、被策略拒绝，或者撤回了项目审批）断开连接。

`success` 是刷新成功的服务器数：重新连接成功的，加上配置未变而保持连接的。
`failed` 是刷新失败的服务器数：连接失败的，以及连接之前就能确定失败的（配置不
合法，或者要求认证却没有给出凭据）。被移除的服务器不计入任何一项。重载会等待
发起的连接结束，握手本身有 60 秒的上限。

`scope` 的对应关系：`user` 只处理用户级（`~/.cac.json` 顶层的 `mcpServers`）的服务器；
`project` 处理项目级（`.mcp.json`）和项目本地的服务器（`~/.cac.json` 里当前工作目录
的条目）；`all` 处理全部，包括插件登记的运行时服务器。

MCP 的项目级配置取自服务的工作目录，它在插件激活时确定。请求里的 `directory` 和
`workspace` 不改变配置的来源。

### 3.3 插件

重载重新读取安装记录和启用状态，并把已启用的插件携带的技能、命令、子代理和 MCP
服务器重新登记一遍，与配置变化时自动做的重新登记是同一个过程。

`success` 是重新登记成功的插件数：已启用，并且清单和组件都能读取的安装。`failed`
是已启用却读不出清单或组件的安装数，原因与插件列表里显示的一致。被禁用的插件不
参与统计。内置的 Cordis 插件由宿主装配，不在重载范围内；重载不改动市场注册表，
重新读取市场是单独的操作（`POST /api/v2/marketplaces/{marketplaceName}/refresh`）。

`scope` 只决定统计哪些安装：`user` 只统计用户级的安装，`project` 统计项目级和项目
本地的安装。登记本身总是处理全部安装。请求里的 `directory` 不影响结果。

## 4. 斜杠命令 `/reload`

斜杠命令插件在注册表里自带一条内置命令 `/reload`，让用户在对话输入里直接触发
重载。它与 `POST /server/reload` 派发同一个事件，汇总规则也相同，然后把每个类型
的结果作为文本直接显示给用户，不提交给模型。

| 输入 | 作用 |
|---|---|
| `/reload` | 重载全部类型，作用域是 `all` |
| `/reload skills mcp` | 只重载列出的类型；也可以用逗号分隔，书写的顺序不影响执行的顺序 |
| `/reload skills scope=project` | 指定作用域，取值 `user`、`project`、`all`；也可以直接写作用域，例如 `/reload project` |

例如 `/reload skills` 在有一份技能加载失败时返回：

```text
已重载 1 个类型（作用域：all），其中 1 个类型有失败。
- skills：成功 2，失败 1
  - broken could not be loaded: missing_frontmatter
```

与 HTTP 接口的差别：

- 它在进程内直接派发事件，不经过 HTTP 接口，所以不与 HTTP 的重载互斥。两次
  `/reload` 之间互斥，前一次还没结束时，后一次返回 `a reload is already in
  progress`。
- 它不向 SSE 总线发布 `server.reloaded`：事件总线属于另一个插件，斜杠命令插件
  不能依赖它。依赖这个事件刷新界面的客户端，在执行 `/reload` 之后需要自行刷新，
  或者改用 HTTP 接口。
- 无法识别的参数返回 `400 validation`；HTTP 接口对非法的枚举值返回 `422`。
- 内置命令先登记，用户自己创建的名为 `reload` 的命令文件因此不能注册为斜杠
  命令。
- `/reload` 出现在斜杠命令的列表里，也会出现在给模型的可用扩展清单中。它的说明
  写明了由用户输入执行。

## 5. 与转发层的配合

- 每个类型只由一个插件应答，转发层对同一类型的多个结果求和时不会重复计数。
- `extensions` 没有订阅者，转发层如实记为失败。因此缺省请求全部类型时响应是
  `207`；只请求 `extensions` 时是 `500`。
- 整体状态码由转发层计算：失败数为 0 是 `200`，有成功也有失败是 `207`，否则是
  `500`。由于没有任何资产时各类型的 `success` 都是 0，在一台还没有任何技能、命令、
  MCP 服务器和插件的机器上，缺省的重载会得到 `500`，即使五个类型都执行成功。
  调用方如果只关心自己的类型，应当在 `types` 里明确列出。

## 6. 测试

| 测试 | 内容 |
|---|---|
| 各插件的 `tests/reload.rs` | 像 Bootstrap 一样派发事件：只应答自己的类型、数量的统计、作用域的处理、技能和命令的斜杠命令立即对齐、MCP 连接与配置一致、插件重新登记 |
| `apps/server/tests/server_reload_endpoints.rs` | 通过真实的 HTTP 接口确认五个类型由各自的插件应答、加载不了的资产被报告、`extensions` 如实记为不可用、`server.reloaded` 事件带出结果，以及 `/reload` 出现在斜杠命令列表里并返回重载的结果 |
| `codeagent-plugin-slash-command` 的 `tests/reload.rs` | `/reload` 的参数解析，以及它通过注册表派发事件、汇总结果并写成文本 |
