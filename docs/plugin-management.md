# 插件管理：接口与实现说明

> 对应分支 `feat/plugin-extension`。实现代码在 `crates/core/plugins/tools-and-extensions/plugin-management`，
> 契约在 `crates/core/contracts/plugin-management-contracts`，HTTP 边界在 bootstrap 的 `plugins.rs`。
> 设计依据是设计仓里的《详细设计-内核-工具与扩展-Agent通用扩展-Plugin》和对应的系统设计；
> 与设计不一致的地方见第 8 节。

## 1. 职责边界

仓库里有三类都叫“插件”的东西，互不替代：

| 插件管理（本文） | `extension_management` | `plugin_framework` |
|---|---|---|
| 以 `.cac-plugin/plugin.json` 为核心的目录型 Agent 插件 | 签名的 Worker/Wasm 包 | Cordis 自身的内置插件 |
| 从市场安装到用户、项目或项目本地的范围 | 验证、安装、选版和路由 | 装配与逆序清理 |
| 可以启用、禁用和卸载 | 在线升级、回滚和紧急撤销 | 不涉及安装 |
| 把插件携带的技能、命令和子代理提供给各自的目录，把它携带的 MCP 服务器登记到 MCP 客户端 | 不提供 Agent 可用的组件 | 不涉及 |
| Service 名 `codeagent.plugin.management` | Service 名 `codeagent.plugin-manager` | 发布 `PluginFrameworkService` |

插件管理只回答“有哪些插件和市场、怎样安装、卸载和启停”。它不解释插件清单里与运行时有关的
高级字段（`userConfig`、`channels`、`outputStyles` 的内容等），这些字段被保留但不产生效果。

## 2. 进程内接口

### 2.1 依赖与装配

- 依赖的 crate：`plugin-management-contracts`（在根 `Cargo.toml` 里声明为 workspace 依赖，写 `workspace = true`）。
- Service 名：`codeagent.plugin.management`，类型是 `PluginManagementService`。
- 服务由 `plugin_management` 插件在 bootstrap 启动时挂载并发布，位于技能、命令、子代理三个目录之后。

```rust
use cordis_plugin_sdk::{InjectSpec, PluginRunContext};
use plugin_management_contracts::PluginManagementService;

fn inject(&self, _: &()) -> InjectSpec {
    InjectSpec::none().require::<PluginManagementService>()
}

async fn apply(&self, context: PluginRunContext, _: &()) -> Result<(), std::io::Error> {
    let plugins = context
        .service_snapshot::<PluginManagementService>()
        .map_err(std::io::Error::other)?;
    // ...
    Ok(())
}
```

插件的适配器另有可选依赖：配置模块（`ConfigSchemaRegistry`、`SettingsProvider`、
`SettingsWriter`）、三个扩展目录和 MCP 客户端（`McpService`）。配置模块没有挂载时，已安装
的插件全部按启用处理，启用和禁用的请求返回 `Unsupported`。某个扩展目录没有挂载时，插件携带
的相应组件不提供；MCP 客户端没有挂载时，插件的 MCP 服务器只被检查和列出，不登记。

MCP 客户端必须先于本插件挂载，并在本插件之后退役：本插件在激活时取得它的句柄，退役时
通过这个句柄移除登记的服务器。

### 2.2 方法

所有方法都是异步的。

| 方法 | 作用 |
|---|---|
| `list(directory, filter)` | 列出在 `directory` 里可见、符合过滤条件的插件。每个插件只返回生效的那一份安装，另含 12 个内置 LSP 插件 |
| `detail(plugin_id, scope, directory)` | 一个插件的详情，包括清单里的说明和组件清单 |
| `install(request)` | 安装一个插件，连同它尚未启用的依赖；同一范围里已有安装时更新 |
| `remove(request)` | 卸载一个范围里的安装 |
| `set_enabled(request)` | 启用或者禁用，返回受影响的反向依赖 |
| `marketplaces()`、`marketplace(name)`、`marketplace_plugin(marketplace, plugin)` | 已登记的市场、市场详情、市场里的一个插件 |
| `add_marketplace(request)` | 登记一个本地来源的市场 |
| `remove_marketplace(name)` | 移除市场，并卸载从它安装的全部插件 |
| `refresh_marketplace(name)` | 从来源重新读取市场的元数据 |
| `set_marketplace_auto_update(name, flag)` | 保存市场是否自动更新的开关 |

`directory` 是客户端的项目目录：请求给出哪个目录，哪个目录就是项目目录，不在它的基础上向上
查找。没有给出时使用服务的工作目录。项目级和项目本地的安装只对它绑定的项目可见。

`plugin_id` 既可以写成 `名称@市场`，也可以只写名称。只写名称时，在已安装的插件（安装时是在
已登记的市场）里查找，结果唯一时才成功。

### 2.3 错误

`PluginError` 与 HTTP 状态码的对应关系：

| 取值 | 含义 | HTTP |
|---|---|---|
| `NotFound` | 插件或者市场不存在 | 404 |
| `Invalid` | 请求或者清单的内容不合法 | 400 |
| `Conflict` | 与现有状态冲突，例如循环依赖、同名市场来自另一个来源 | 409 |
| `PermissionDenied` | 市场的白名单或黑名单拒绝了来源，或者跨市场的依赖没有得到允许 | 403 |
| `Unsupported` | 目前没有提供的能力，例如远程来源、卸载内置插件 | 400 |
| `Unavailable` | 记录文件或设置无法读写，或者服务已经退役 | 503 |

### 2.4 行为保证

- 每次操作都重新读取记录文件，不在内存里保存副本。会改动状态的操作串行执行。
- 安装记录和市场注册表都先写临时文件、落盘后再改名覆盖。文件里有不合法的条目时跳过那一条，
  其余条目照常使用。
- 安装目录先复制到同一上级目录下的临时目录，全部成功后才替换目标目录。
- 状态每改动一次，都会按新的状态重新登记插件携带的技能、命令和子代理；三个目录每次查询
  都重新扫描，所以改动立即生效，不需要重载。
- 插件退役时注销它登记的全部来源。之后调用方持有的服务句柄返回 `Unavailable`。

## 3. HTTP 接口

路径与 `core-openapi` 里的契约一致。v1 没有插件的操作。

| 操作 | 方法与路径 | 鉴权 | 说明 |
|---|---|---|---|
| `plugin.list` | `GET /api/v2/plugin` | 读作用域 | 查询参数 `search`、`scope`、`status`、`builtin`、`directory` |
| `plugin.detail` | `GET /api/v2/plugin/{pluginId}` | 读作用域 | 查询参数 `scope`、`directory` |
| `plugin.add` | `POST /api/v2/plugin/add` | 根令牌 | 请求体 `pluginId`（必填）、`marketplaceId`、`version`、`scope`、`directory` |
| `plugin.remove` | `DELETE /api/v2/plugin/{pluginId}` | 根令牌 | 查询参数 `scope`、`keepData`、`directory` |
| `marketplace.list` | `GET /api/v2/marketplaces` | 读作用域 | |
| `marketplace.add` | `POST /api/v2/marketplaces` | 根令牌 | 请求体 `source` |
| `marketplace.detail` | `GET /api/v2/marketplaces/{marketplaceName}` | 读作用域 | 含市场里的插件 |
| `marketplace.plugin.detail` | `GET /api/v2/marketplaces/{marketplaceName}/plugins/{pluginName}` | 读作用域 | |
| `marketplace.remove` | `DELETE /api/v2/marketplaces/{marketplaceName}` | 根令牌 | 连带卸载该市场的插件 |
| `marketplace.refresh` | `POST /api/v2/marketplaces/{marketplaceName}/refresh` | 根令牌 | |

契约里要求 `extensions:read` 的三个市场读操作按读作用域处理，与技能、命令、子代理的读接口相同。

下面两条路由在契约里没有定义，TUI 的插件面板依赖它们，请求和响应的形状取自 TUI 的设计：

| 路由 | 请求 | 响应 |
|---|---|---|
| `POST /api/v2/plugin/enable` | `{"pluginId": "名称", "enabled": true, "directory": "…"}` | `{"success": true, "message": "…", "pluginId": "…", "scope": "…", "reverseDependents": []}` |
| `PATCH /api/v2/marketplaces/{marketplaceName}/auto-update` | `{"autoUpdate": true}` | `{"success": true, "message": "…"}` |

约定：

- 鉴权：写操作（安装、卸载、启停、登记、移除和刷新市场）只接受本机启动器的令牌，设备令牌返回
  403 `auth.root_token_required`；没有携带令牌返回 401。
- `directory` 是客户端的项目目录，可以是任何存在的目录。`workspace` 参数没有对应的实现，带上
  它返回 400。
- `scope` 在安装、卸载和详情里是 `user`、`project`、`local` 之一；列表还可以用 `managed` 筛出
  内置插件。`additional` 没有对应的实现。
- 列表项的 `status` 字段不在契约里，客户端按 `enabled` 和 `errors` 推导；服务端支持用 `status`
  过滤。
- 名为 `add` 或 `enable` 的插件无法通过详情和卸载的路径访问，因为静态路径优先于路径参数。
- 错误响应沿用服务端统一的格式，`code` 取 `not_found`、`validation`、`conflict`、
  `permission_denied`、`unsupported`、`unavailable` 之一，`detail` 是原因。

## 4. 文件与目录

插件根目录默认是 `~/.cac/plugins`，可以用环境变量 `CODEAGENT3_PLUGIN_CACHE_DIR` 覆盖。

| 位置 | 内容 |
|---|---|
| `installed_plugins.json` | 安装记录 |
| `known_marketplaces.json` | 市场注册表 |
| `marketplaces/<市场>/` | 市场元数据的缓存，是来源目录的完整副本 |
| `cache/<市场>/<插件>/<版本>/` | 插件源码的缓存。各个范围、各个项目的安装共用同一个位置 |
| `data/<市场>/<插件>/` | 插件的数据目录。更新时保留，卸载时按 `keepData` 决定是否删除 |

**安装记录**（`installed_plugins.json`，第 2 版）：

```json
{
  "version": 2,
  "plugins": {
    "toolkit@team": [
      {
        "scope": "user",
        "installPath": "C:/Users/me/.cac/plugins/cache/team/toolkit/1.0.0",
        "version": "1.0.0",
        "installedAt": "2026-12-08T08:00:00Z",
        "lastUpdated": "2026-12-08T08:00:00Z",
        "projectPath": null
      }
    ]
  }
}
```

每个插件在每个范围里各有一条记录。项目级和项目本地的记录在 `projectPath` 里写明绑定的项目
目录。启动和每次整理时，安装目录已经不存在的记录被移除。

**市场注册表**（`known_marketplaces.json`）：

```json
{
  "team": {
    "source": { "source": "directory", "path": "C:/markets/team" },
    "installLocation": "C:/Users/me/.cac/plugins/marketplaces/team",
    "lastUpdated": "2026-12-08T08:00:00Z",
    "autoUpdate": false
  }
}
```

**启用状态**记录在设置文件的 `enabledPlugins` 字段里，键是插件的标识，值是 `true` 或 `false`：

| 范围 | 设置文件 |
|---|---|
| 用户级 | 用户目录下的 `settings.json` |
| 项目级 | `<项目>/.cac/settings.json` |
| 项目本地 | `<项目>/.cac/settings.local.json` |

一个插件是否启用，取对它最具体的那一层记录；三层都没有记录时，已安装的插件视为启用，内置
插件视为禁用。读写都经过配置插件，因此 `enabledPlugins` 是配置模块认识的一个字段。

**市场的白名单和黑名单**记录在用户级 `settings.json` 的两个字段里，由用户直接编辑：

| 字段 | 作用 |
|---|---|
| `strictKnownMarketplaces` | 非空时，只有与其中一项匹配的市场才能登记 |
| `blockedMarketplaces` | 与其中一项匹配的市场不能登记 |

每一项可以是一个字符串（与市场的本地路径相同，或者按 `*`、`?` 通配后相同），也可以是
带有 `pathPattern`（匹配路径的正则）的对象。远程来源的规则不会匹配本地的市场。这两个字段
同样经过配置插件读取，并且只认用户级的设置，项目目录里的设置不能放宽或收紧它们。

**缓存的整理**：卸载或更新之后不再被任何安装使用的版本目录不立即删除，而是写入一个孤儿标记
（`.orphaned`，内容是时间戳）。标记超过 7 天的目录在下一次整理时删除；这期间如果又被安装，
标记被去掉。整理在服务启动时和每次安装、卸载之后进行。

## 5. 插件与市场的清单

**`plugin.json`**。本模块使用的字段：

| 字段 | 说明 |
|---|---|
| `name` | 必填。1 到 64 个字符，可以使用字母、数字、`-` 和 `_`，以字母或数字开头 |
| `version` | 语义化版本。`1` 和 `1.2` 分别补全为 `1.0.0` 和 `1.2.0` |
| `description`、`author`、`homepage`、`repository`、`license`、`keywords` | 说明信息，原样提供给详情接口。`author` 可以是对象，也可以是一个名字 |
| `dependencies` | 依赖的其他插件，每项写成 `名称`、`名称@市场` 或 `{"name": …, "marketplace": …}` |
| `mcpServers` | MCP 服务器的声明：一个或多个 `.mcp.json` 文件的路径，或者直接写出的对象。它覆盖插件根目录 `.mcp.json` 里的同名服务器，见第 6 节 |
| `commands` | 命令的位置（一个或一组路径），或者以名称为键的映射 |
| `skills`、`agents`、`hooks`、`workflows`、`outputStyles` | 相应组件的位置；没有声明时使用同名的默认目录，钩子默认在 `hooks/hooks.json` |

其余字段被保留，不解释。位置必须是插件目录内的相对路径，可以以 `./` 开头。

名称里不允许句点和冒号，因为它会成为技能和命令名称的一部分，而技能和命令的名称不允许带
句点。界面输入框接受的名称范围比这里略宽，带有这些字符的插件在安装时被拒绝。

**组件的发现**。没有声明位置时，按下面的默认规则找出插件携带的组件：

| 组件 | 默认位置 | 名称 |
|---|---|---|
| 技能 | `skills/` | 含有 `SKILL.md` 的目录。子目录用冒号连接，例如 `deep:nested` |
| 命令 | `commands/` | Markdown 文件的相对路径，子目录用冒号连接 |
| 子代理 | `agents/` | 目录下直接的 Markdown 文件 |
| 钩子 | `hooks/hooks.json` | 文件名 |
| MCP 服务器 | `.mcp.json` | `plugin:插件名:服务器名`，见第 6 节 |
| 输出样式 | `output-styles/` | Markdown 文件的文件名 |
| 工作流 | `workflows/` | JavaScript 文件的文件名 |

清单明确声明的位置不存在时，详情接口的 `errors` 里给出说明，插件的状态为加载失败；默认位置
不存在只表示插件没有这类组件。

**`marketplace.json`**：`name`（必填）、`owner`、`plugins`（必填）、`description`、`version`、
`forceRemoveDeletedPlugins`、`allowCrossMarketplaceDependenciesOn`、`metadata`。市场里插件的
名称不能重复。`plugins` 的每一项是 5.1 节里的说明字段加上 `source`。

**来源**。目前支持本地的来源：

| 对象 | 支持的写法 |
|---|---|
| 市场 | 一个含有 `.cac-plugin/marketplace.json` 的目录，或者直接指向这个文件的路径。可以是绝对路径，也可以是相对于服务工作目录的路径 |
| 市场里的插件 | 相对市场根目录的路径；没有声明时是 `plugins/<名称>` |

Git、GitHub、URL、npm 和 pip 的来源返回 `Unsupported`。形如 `所有者/仓库` 的来源按 GitHub 的
简写处理。

## 6. 插件携带的组件

已启用的插件把它的技能、命令和子代理提供给各自的目录，并把它携带的 MCP 服务器登记到
MCP 客户端：

- 技能和命令的名称带上 `插件名:` 前缀，来源层级是插件来源（用户级、项目级或项目本地的插件）。
  同名裁决时，插件来源的优先级高于项目级的普通资产。这些资产由插件维护：状态是锁定的，不能
  通过技能或命令的接口删除。
- 项目级和项目本地的插件只在它绑定的项目目录里生效。
- 子代理沿用定义文件里的名称，来源是 `plugin`。子代理的名称只允许小写字母、数字和连字符，
  不能带 `插件名:` 前缀。子代理目录不按项目目录区分定义，因此只有对服务的工作目录生效的插件
  才提供子代理。
- 只在清单里以映射声明的命令会出现在组件清单里，不注册为斜杠命令。

插件被禁用或卸载后，这些组件随之消失。插件携带的钩子和 LSP 服务器目前只在组件清单里
列出名称。

`server.reload` 的 `plugins` 类型会重新读取安装记录和启用状态，再把这些组件重新登记一遍，
过程与配置变化时自动做的重新登记相同。结果的含义见
[server-reload-participants.md](server-reload-participants.md)。

### 6.1 MCP 服务器

**声明的位置**。服务器的配置格式与 MCP 客户端读取的配置相同。本地进程类型的服务器可以不写
`type`：

```json
{
  "notes": { "command": "notes-server", "args": ["${CODEAGENT3_PLUGIN_DATA}"] },
  "remote": { "type": "http", "url": "https://example.com/mcp" }
}
```

服务器来自两个位置，清单里的声明覆盖插件根目录 `.mcp.json` 里的同名服务器：

- 插件根目录的 `.mcp.json`；
- 清单的 `mcpServers` 字段：直接写出的对象，或者一个或多个 `.mcp.json` 文件的路径。

配置里的字符串可以用 `${CODEAGENT3_PLUGIN_ROOT}`（插件的安装目录）和
`${CODEAGENT3_PLUGIN_DATA}`（插件的数据目录）引用插件自己的位置。本地进程类型的服务器
还会在这两个环境变量里得到这两个目录，配置里显式写出的值保留不变。数据目录在第一次登记
时创建。

**登记**。插件启用后，它的每台服务器以 `plugin:插件名:服务器名` 登记到 MCP 客户端
（`codeagent.mcp`）：

- 服务器只在 MCP 客户端的内存里登记，不写入任何设置文件，在 MCP 的状态里属于 `dynamic`
  作用域。
- 连接、工具的登记和调用都由 MCP 客户端负责。插件的服务器与用户配置的服务器遵守同一组
  允许、拒绝和停用的名单；连接失败不报告为插件的错误，而是体现在 MCP 的状态里。
- 插件被禁用、卸载或者更新，或者它所在的市场被移除时，它的服务器被移除，工具随之注销；
  重新启用后再次登记。插件管理退役时，它登记的全部服务器被移除。

某台服务器的配置不合法时，它不会被登记，插件详情的 `errors` 里给出是哪一台服务器和原因，
插件的状态为加载失败；插件的其余组件照常提供。

MCPB（`.mcpb`、`.dxt`）文件和 `channels` 里的服务器目前不支持。

## 7. 内置插件

12 个内置 LSP 插件以 `名称@builtin` 出现在列表里，范围为 `managed`，默认禁用，不能卸载。
启用状态记录在用户级设置的 `enabledPlugins` 里。把启用后的 LSP 服务器注册到运行时不属于
本模块，在它提供之前，启用内置插件除了保存状态之外没有其他效果。

## 8. 与设计不一致的地方和处理方式

| 事项 | 设计里的说法 | 这里的做法 |
|---|---|---|
| 接口的路径和版本 | 详细设计写的是 `/api/v1/plugin…` 等 v1 路由 | 采用接口表的路径，只有 v2 |
| Service 名 | `codeagent.plugin-manager` | 这个名字已被签名包的管理使用，改为 `codeagent.plugin.management` |
| 安装范围 | 四级加会话级、五级等几种说法 | 安装、卸载和启用接受用户、项目、项目本地三个范围 |
| 项目级和本地级的源码位置 | 一处写统一缓存，一处写在项目目录下 | 统一缓存，项目绑定记录在 `projectPath` |
| 子代理的命名空间 | `插件名:子代理名` | 沿用定义里的名称，因为子代理的名称规则不允许冒号 |
| `pluginId` 的写法 | 路径参数是纯名称，列表返回 `名称@市场` | 两种写法都接受 |
| 启用、禁用和市场自动更新 | 没有契约 | 按 TUI 的设计实现，注明没有契约 |
| 移除市场 | TUI 期待连带卸载插件，接口表没有提到 | 连带卸载 |
| 更新后的生效方式 | 需要重启会话，或者执行 `/reload` | 立即生效 |
| 事件 | 详细设计定义了 9 个事件 | 目前没有发布事件 |

## 9. 当前的限制和需要对齐的事项

- 远程来源的市场和插件（Git、GitHub、URL、npm、pip）没有实现，对应的安全门控（企业网络策略、
  npm 禁用生命周期脚本）也没有实现。市场的白名单和黑名单已经生效，只针对本地来源。
- 插件携带的钩子、LSP 服务器和工作流没有注册到运行时，只列出名称。插件携带的 MCP 服务器
  只支持 `.mcp.json` 和清单里的声明；MCPB（`.mcpb`、`.dxt`）文件和 `channels` 没有支持。
- MCP 客户端把运行时登记的服务器与用户配置的服务器同等对待，不按会话隔离。插件的服务器
  属于 `dynamic` 作用域，在同名的服务器里优先级最高。
- 内置 LSP 插件启用后没有效果，等待 LSP 的运行时。
- AI 市场（`aimarket`）、`market.*` 和 `component.*` 接口、市场的自动更新、下架检测没有实现。
  `autoUpdate` 开关只被保存。
- 没有 `--plugin-dir` 的会话级临时加载，也没有只读的种子目录、ZIP 缓存模式和 `.claude/plugins/`
  兼容目录。
- 安装和卸载之后不发布 `plugin.added`、`plugin.list.changed` 事件。TUI 依赖后者来刷新列表，
  目前依靠安装等操作返回之后重新拉取列表。
- 子代理目录不按项目目录区分定义，其他项目里安装的插件不提供子代理。
- 命令行（`plugin list`、`plugin install` 等）没有提供，属于 `cli_plugin_commands`。
- 技能模块在退役时用后台任务撤销目录的写入资格。后台任务在取消时会被直接丢弃，清理部分
  不会执行；这里改用框架的退役钩子（`defer`）。宿主让 MCP 客户端在本插件之后退役，退役时
  才能移除登记的服务器。
