# 技能管理（Skill Management）

CodeAgentCore 的文件型技能目录。本插件是 `tools-and-extensions` 下的一个
Cordis L2，发布 `codeagent.skill.catalog`。模型加载技能和命令所用的
**`Skill`** 工具和按关键词发现技能与命令的 **`skill_search`** 工具也由本插件
登记到 Tool Runtime。

文件型提示词命令的目录也由本插件提供：配置带有命令目录时
（`SkillConfig::with_commands`），同一个插件再创建并发布命令目录
`codeagent.command.catalog`，见下面“命令目录”一节。

## Service

```rust
// 在插件的 apply 中：ctx 是 PluginRunContext。
let catalog = ctx.service_snapshot::<skill_command_contracts::SkillCatalogService>()?;
let skills = catalog.list()?;
let detail = catalog.get("safe-edit")?;
let body = catalog.load("safe-edit")?;
catalog.set_enabled("safe-edit", false)?;
```

| 方法 | 用途 |
|---|---|
| `list()` | 含启用/禁用状态的摘要，按名称排序 |
| `get(name)` | 元数据及完整指令正文（禁用时详情仍可读） |
| `load(name)` | 供实际使用的正文；禁用的技能返回 `Disabled` |
| `set_enabled(name, enabled)` | 切换状态并持久化到 `extensions/skills.json` |

`get` 和 `load` 目前原样返回 Markdown 正文。参数替换、`when_to_use`、
调用策略和更丰富的 frontmatter 均留待后续；当前只从 frontmatter 读取
`name` 和 `description`。

## 来源

内置的 `FileSystemSkillProvider` 扫描：

- `~/.cac/skills`
- `<cwd>/.cac/skills`

目录 bundle 形式（`<name>/SKILL.md`）和单文件形式（`<name>.md`）都被接受。
frontmatter 省略 `name` 时回退到目录名/文件名；`description` 回退到正文
第一行。非法文件会被记录并跳过。

每个 scope 是一个独立的 Provider（`FileSystemSkillProvider::user` /
`::project`）。重名先按 **scope** 裁决（project 胜过 user），再按 Provider 的
`priority()`，最后按注册顺序——因此外部 Provider 无需关心自己何时注册。
只有 `user` 和 `project` 两个 scope。

## 扩展

其他插件可以接入新来源，无需改动文件系统实现：

```rust
let registration = catalog.register_provider(Arc::new(MySkillProvider));
// 把 `registration` 保存在所属代次中；句柄 drop 时即注销。
```

`MySkillProvider` 实现 `core_contracts::SkillProvider`（`list`/`get`）。
可见性由注册表统一管理。

## 斜杠命令

挂载 `slash-command` 后，每个发现的技能都会注册为 **`/<skillname>`**。
调用它会将技能正文作为用户 Turn 提交，效果等同于用户粘贴了这段 Markdown。

- 被禁用的技能不能调用（`load` 返回 `Disabled`）。
- 插件每秒轮询目录，随文件出现或消失注册/注销命令，因此新技能无需重启
  即可使用。
- 对注册表的依赖是可选的：没有它时目录照常工作，只是不注册任何命令。

启用/禁用通过 `SkillCatalogService::set_enabled`（SDK）暴露，
不通过斜杠命令。

## 模型所用的工具

模型从每次请求的上下文里读到可用资产的名称和说明（由 `extension-context`
注入），再用 `Skill` 按名称加载技能或命令的正文；不在上下文里的资产先用
`skill_search` 按关键词找到。

| 工具 | 作用 | 登记方式 |
|---|---|---|
| `Skill` | 参数 `{ "name": "<skill-or-command>" }`，返回正文 | 可延迟：开启延迟加载后，模型先经 `ToolSearch` 发现它再调用 |
| `skill_search` | 参数 `{ "query": "<关键词>", "top_k": 5 }`，返回名称和说明 | 常驻：它是延迟加载的发现入口；技能搜索关闭时不登记 |

- 两个工具的描述是固定文字，不列出任何资产；同名裁决与上下文里的清单一致：
  有斜杠注册表时加载注册表记录的归属，没有注册表时 **command 胜过**同名的 skill。
- 被禁用的技能在加载时拒绝；未知的名称是模型的输入错误，不是执行失败。
- 工具名就是权限规则匹配所用的名字（`Skill`、`skill_search`）。

登记由组合根开启：`SkillConfig::for_data_dir(..)` 和 `SkillConfig::new(..)`
只提供目录；组合根用 `with_tool` 带上宿主签发的权限 scope，插件在挂载时
登记两个工具。

```rust
let config = SkillConfig::for_data_dir(&data_dir)
    .with_tool(SkillToolConfig::from_authority(&tool_authority));
root.plugin(SkillPlugin, config).await?;
```

`scope` 必须由宿主签发：`SkillToolConfig::from_authority` 从持有
`ToolAuthority` 的组合根派生根 scope 和登记归属，插件不自行创建权限域。
工具运行时是可选依赖：没有挂载它时目录照常工作，只是不登记工具。

两个工具取命令目录的方式有两种：技能插件自己发布命令目录时（见下一节），
直接把它交给两个工具；没有发布时，两个工具在每次调用时从已发布的服务里
查找命令目录和斜杠命令注册表，所以有命令目录就服务命令，没有就只服务技能。

## 命令目录

命令是一个带 YAML 文件头的 Markdown 文件，文件路径决定名称，子目录构成 `:`
命名空间（`team/fix.md` 对应 `team:fix`）。命令目录与技能目录是两份互相独立
的目录，各自的规则保持不变：命令没有启用状态，项目级来源从工作目录逐级向上
查找，到用户主目录之前停止。

命令目录由组合根决定是否提供：

```rust
let config = SkillConfig::for_data_dir(&data_dir)
    .with_tool(SkillToolConfig::from_authority(&tool_authority))
    .with_commands(CommandConfig::for_data_dir(&data_dir, &cwd));
root.plugin(SkillPlugin, config).await?;
```

`SkillConfig::for_data_dir(..)` 和 `SkillConfig::new(..)` 默认不带命令目录。
带上之后，同一个插件在发布技能目录之外再发布一个服务
`codeagent.command.catalog`（`CommandCatalogService`，类型和服务名都在
`skill-command-contracts` 里），并完成原来由单独的命令插件完成的全部工作：

- 命令的接口（`/api/v{1,2}/command…`），处理函数在 `src/command/http.rs`；
  这些接口在未挂载时仍对外声明并返回 503，声明与技能接口合在同一份
  `HTTP_ROUTES` 里；
- 命令的斜杠命令同步：技能目录先同步，命令目录后同步，所以同名的技能和命令
  以技能为先，与合并前两个插件的挂载顺序一致；
- `server.reload` 的 `commands` 类型：重新扫描、重新收集命令定义的钩子，并让
  斜杠命令立即与目录对齐（`src/command/reload.rs`）；`skills` 类型由另一个
  监听应答（`src/reload.rs`）；
- 命令定义的钩子 `command/definitions`：启动后、配置变化后和重载命令时收集
  （`src/command/hook_definitions.rs`），见
  [`docs/command-definitions-hook.md`](../../../../../docs/command-definitions-hook.md)。

不带命令目录时这些都不做，命令的接口返回 503（`command catalogue is not mounted`）。

一个插件发布两个服务靠的是在同一次 `apply` 里调用两次 `context.provide(..)`：
每次按服务的类型分别登记，互不覆盖；其他插件用
`service_snapshot::<CommandCatalogService>()` 或
`context.reflect().get::<CommandCatalogService>(ServiceVisibility::Published)`
都能取到它。

产品宿主整体替换技能插件时，命令目录也一并由替代实现提供：替代实现不提供，
本进程就没有命令目录。

## 当前范围

包含列表/详情/启用/禁用/加载、Provider 注册、斜杠命令和模型所用的两个
工具。scope 分层、排序、变更事件、运行时注册和异步 Provider 均为后续
工作；新增时上述 Service 名保持不变。

## 测试

```powershell
cargo test -p codeagent-plugin-skill-management
```

| 套件 | 覆盖 |
|---|---|
| `tests/unit/skill_tool.rs` | 描述不含任何资产且不随来源变化、command 胜过 skill、禁用、未知、只挂一个目录、文件变化 |
| `tests/unit/search/tests.rs` | `skill_search` 的分词、同义词、评分和输出 |
| `tests/skill_tool_plugin.rs` | 向真实的 `ToolRuntimeService` 登记：名称、来源标签、只读效果、schema、描述符把原始输出转成文本；技能插件带工具配置时登记两个工具、不带时不登记、没有工具运行时目录照常发布、技能插件自己发布命令目录时两个工具直接使用它、别的插件晚挂载命令目录时工具在调用时找到它 |
| `tests/command_*.rs` | 命令目录：真实文件布局上的增删查改、策略字段、按工作目录扫描和逐级向上的项目目录、斜杠命令及其命名空间、接口的身份边界和 v1/v2 响应形状、`commands` 类型的重载、命令定义的钩子、`context: fork` 的子任务（源码在 `src/command/`） |
| `tests/support/mod.rs` | 上面这些套件共用的小工具：只带命令配置的技能插件配置，以及过滤掉内置项的注册表名称列表 |
| `tests/skill_tool_tool_policy.rs` | 模型经 `Skill` 工具加载技能时的工具限制和运行级规则 |
| `tests/contract.rs` | 工厂拒绝属于其他逻辑所有者的组件 |
