# 命令管理（Command Management）

CodeAgentCore 的文件型提示词命令目录。本插件是 `tools-and-extensions` 下的
一个 Cordis L2，发布 `codeagent.command.catalog`。

命令是一个带 YAML frontmatter 的 Markdown 文件；文件路径决定其名称，
子目录构成 `:` 命名空间（`team/fix.md` → `team:fix`）。

它刻意**不是**一个面向 UI 的斜杠命令注册表：不解析 `/name`、不注册 handler，
也不对 Agent 执行命令。它只发现本地提示词资产，并把内容返回给消费方。

## Service

```rust
// 在插件的 apply 中：ctx 是 PluginRunContext。
let catalog = ctx.service_snapshot::<skill_command_contracts::CommandCatalogService>()?;
let commands = catalog.list()?;
let detail = catalog.get("team:fix")?;
let body = catalog.load("team:fix")?;
```

| 方法 | 用途 |
|---|---|
| `list()` | 命令摘要，按名称排序 |
| `get(name)` | 元数据及完整提示词正文 |
| `load(name)` | 供实际使用的提示词正文 |

`get` 和 `load` 目前原样返回 Markdown 正文。参数替换、`when_to_use`、
`argument-hint` 和更丰富的 frontmatter 均留待后续；当前只使用 `description`
（以及由文件名得到的名称）。

## 来源

内置的 `FileSystemCommandProvider` 扫描：

- `~/.cac/commands`
- `<cwd>/.cac/commands`

每个 scope 是一个独立的 Provider（`FileSystemCommandProvider::user` /
`::project`）。重名先按 **scope** 裁决（project 胜过 user），再按 Provider 的
`priority()`，最后按注册顺序——因此外部 Provider 无需关心自己何时注册。
只有 `user` 和 `project` 两个 scope。符号链接会被跳过；过大或格式错误的文件
会被记录并跳过。`description` 缺省回退到正文第一行。

## 扩展

其他插件可以注册额外的命令来源：

```rust
let registration = catalog.register_provider(Arc::new(MyCommandProvider));
// 把 `registration` 保存在所属代次中；句柄 drop 时即注销。
```

`MyCommandProvider` 实现 `core_contracts::CommandProvider`（`list`/`get`）。

## 与技能的关系

两个目录共用同一个文件解析 crate，但它们是独立的 Service 和 crate。
如果某个名称在两边都存在，由消费方决定优先级；两个插件从不互相调用。

## 斜杠命令

挂载 `slash-command` 后，每个发现的资产都会注册为 **`/<name>`**，
子目录构成 `:` 命名空间：

| 文件 | 命令 |
|---|---|
| `review.md` | `/review` |
| `team/fix.md` | `/team:fix` |

调用它会将提示词正文作为用户 Turn 提交。插件每秒轮询目录，随文件变化注册
或注销命令，因此新命令无需重启即可使用。对注册表的依赖是可选的。

## 当前范围

仅包含列表/详情/加载和 Provider 注册。启用/禁用、scope 分层、排序、
变更事件、运行时注册、异步 Provider 以及面向 UI 的命令 handler 注册表
均为后续工作。
