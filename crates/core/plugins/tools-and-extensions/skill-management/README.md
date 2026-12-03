# 技能管理（Skill Management）

CodeAgentCore 的文件型技能目录。本插件是 `tools-and-extensions` 下的一个
Cordis L2，发布 `codeagent.skill.catalog`。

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

## 当前范围

仅包含列表/详情/启用/禁用/加载和 Provider 注册。scope 分层、排序、
变更事件、运行时注册、异步 Provider 以及面向模型的 `skill` 工具均为
后续工作；新增时上述 Service 名保持不变。
