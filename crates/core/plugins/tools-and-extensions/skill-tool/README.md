# Skill 工具（skill-tool）

向 Tool Runtime 注册唯一的 **`Skill`** 工具，让模型能按名称加载技能和提示词命令。

本插件不拥有任何注册表。它依赖 Tool Runtime 的契约（`ToolRuntimeService`，由
另一个插件提供），以及在挂载时依赖技能与命令目录 Service：

```text
skill-management    ──publish──▶ SkillCatalogService ───┐
command-management  ──publish──▶ CommandCatalogService ─┤
                                                       ▼
tool-runtime ──publish──▶ ToolRuntimeService ◀──register── skill-tool
                                  ▲
                       agent-loop ──invoke("Skill")──┘
```

## 设计

依据 Agent 扩展详细设计（Command §36）：命令与技能共用一个工具
（`Skill`，`SKILL_TOOL_NAME`）。工具描述是一段固定的说明，只讲用途；可用
资产及其说明由上下文注入（`extension-context`）随每次请求提供。模型从
请求上下文里读到名称后，以 `{ "name": "<asset>" }` 调用工具。

| 规则 | 行为 |
|---|---|
| 同名冲突 | 与上下文里的列表使用同一裁决：挂有斜杠注册表时，加载注册表中胜出的那一方（先注册者胜出，通常是先挂载的 skill 目录）；没有注册表时 **command 胜过**同名的 skill |
| 被禁用的 skill | 加载时拒绝（`Execution`） |
| 未知名称 | `InvalidInput`——模型写错了，不是执行失败 |
| 执行模式 | `Parallel`——加载提示词是无副作用的读取 |
| 效果 | `ReadOnly` |

描述里刻意不列出资产。描述在注册时生成一次，而调用是按调用当时的目录解析
名称的；如果把列表写进描述，同名资产被替换之后，模型会照旧说明选一个名称，
拿到的却是另一份正文。目录在每次查询时重新扫描，因此新文件无需重新注册
即可被工具加载。

同名裁决也必须与列表一致。列表来自斜杠注册表，注册表保留先注册的处理器；
如果工具始终先查 command 目录，就会出现“列表描述的是 skill，工具返回的却是
同名 command 的正文”。所以挂有注册表时，工具按注册表里的描述判断名称归哪
一方，再从对应的目录加载。注册表只记录描述、不记录来源，所以判断方式是
比较注册表中的描述与 skill 的描述；两者相同即视为 skill 持有该名称。

## 注册

注册走 PR #9 之后的 Tool Runtime 契约：

```rust
let definition = ToolDefinition::new(name, description, schema, vec![], mode, executor, output_descriptor)?
    .with_effect(ToolEffect::ReadOnly);
runtime.register(&scope, definition, ToolRegistrationOptions::new(owner, source))?;
```

- **`scope` 必须由宿主签发**。插件通过 [`SkillToolConfig`] 接收权限 scope 和
  注册归属，由持有 `ToolAuthority` 的组合根构造（`SkillToolConfig::from_authority`）。
  插件不自行创建权限域。
- 执行器只产出原始输出（`ToolBodyOutput`），由同属一次注册的
  `ToolOutputDescriptor` 把它转成模型看到的 `ToolResult`。
- 注册句柄归一个与 fiber 同寿命的任务所有；fiber 释放时任务被取消，句柄
  drop，工具即被注销。同一 scope 上重复注册由运行时以 `Duplicate` 拒绝。

## 依赖

| Service | 级别 | 用途 |
|---|---|---|
| `codeagent.tool.runtime` | 必需 | 注册目标；没有它 fiber 停在 `Pending` |
| `codeagent.skill.catalog` | 可选 | 技能来源 |
| `codeagent.command.catalog` | 可选 | 命令来源 |

## 组合根的接线

```rust
let authority = ToolAuthority::new();          // 宿主持有的权限签发者
let config = SkillToolConfig::from_authority(&authority);
let root = runtime.context();
root.plugin(SkillToolPlugin, config).await?;
```

`ToolAuthority` 是进程级的信任签发者，由组合根创建并长期持有；运行时本身
用 `ToolRuntimeService::new(authority.verifier(), backend)` 构造，两者必须来自
同一个 `authority`，否则工具注册到的 scope 不会被运行时接受。

## 尚未实现

设计中的参数替换、`allowed-tools` 预授权和 `context: fork` 子代理执行尚未
实现；它们属于本插件的执行器。

## 测试

```powershell
cargo test -p codeagent-plugin-skill-tool
```

| 套件 | 覆盖 |
|---|---|
| `tests/unit/skill_tool.rs` | 描述不含任何资产且不随来源变化、command 胜过 skill、禁用、未知、只挂一个目录、文件变化 |
| `tests/plugin.rs` | 向真实的 `ToolRuntimeService` 注册：名称、只读效果、schema、描述符把原始输出转成文本 |
| `tests/contract.rs` | 工厂拒绝属于其他逻辑所有者的组件 |
