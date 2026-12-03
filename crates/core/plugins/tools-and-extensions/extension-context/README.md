# 扩展上下文（extension-context）

把可用的技能与提示词命令注入系统提示词，让模型发现 `/名称` 形式的扩展。

本插件是 `tools-and-extensions` 下的一个 Cordis L2。它自身不拥有状态，只做
一件事：向 `ContextPromptService` 注册一个提示词段落，段落每次组装时动态
读取技能目录和命令目录。

```text
skill-management    ──publish──▶ SkillCatalogService ───┐
                                                       ├──▶ extension-context ──register_section──▶ ContextPromptService
command-management  ──publish──▶ CommandCatalogService ─┘                                                      ▲
                                                                                                     agent-loop 组装 system prompt
```

## 段落

| 属性 | 值 | 说明 |
|---|---|---|
| `name` | `available_extensions` | 不与 `PROTECTED_SECTION_NAMES` 冲突 |
| `priority` | `200` | 排在产品前言（0）和环境信息（100）之后 |
| `cache_break` | `true` | 易失段落，每个 Turn 重算 |

渲染结果是一个稳定的列表，按名称排序：

```text
可用扩展（技能与命令）。调用方式：在输入中以 `/名称` 单独一行引用，正文会作为你的下一条指令载入。
- `/deploy`: Ship the workspace
- `/review`: Review a change
- `/team:fix`: Fix an issue
```

只列出**已启用**的技能。两个目录独立：同名的技能和命令都保留，由用户选择。
没有可用资产时段落为空串，组装器会丢弃。

## 为什么是易失段落

目录在会话期内可变（启用/禁用、文件增删），而 `ContextPrompt` 只在自身的
注册、注销和生命周期事件时让普通段落的会话缓存失效。作为易失段落，它每个
Turn 重算一次，因此目录变化在下一个 Turn 反映到提示词中，无需重新注册。

同一 Turn 内提示词保持不变是 `ContextPrompt` 的既定语义。需要在当前 Turn 内
立即反映变化时，调用方可以调 `ContextPromptApi::invalidate_sections`。

## 依赖

| Service | 级别 | 用途 |
|---|---|---|
| `codeagent.context.prompt` | 可选 | 注册目标；未挂载时插件不注册任何段落 |
| `codeagent.skill.catalog` | 可选 | 技能来源 |
| `codeagent.command.catalog` | 可选 | 命令来源 |

三个都是可选依赖：缺少提示词服务时无事可做；缺少某个目录时只列另一个。

## 注册句柄的生命周期

`PromptSectionHandle` 只是 `{ id }`，不是 RAII 句柄：drop 它不会注销段落。
本插件把句柄保存在一个与 fiber 同寿命的任务里，取消时显式调用
`unregister_section`。如果任务没有被取消就被丢弃（例如直接 drop 整个运行时），
注销不会执行。

## 只能挂载一次

`ContextPrompt::register_section` 不按名称查重：同名段落每注册一次，提示词里
就会多出现一份目录。本插件不在自己内部做防护——进程级的登记标记在运行时被
直接丢弃时会永久卡住，而通过组装提示词来自检的结果会受极简模式和模板影响。
“一个运行时只挂载一次”由组合根保证；`tests/plugin.rs` 中的
`the_section_is_registered_exactly_once` 断言单次挂载后段落恰好出现一次。

## 测试

```powershell
cargo test -p codeagent-plugin-extension-context
```

`tests/plugin.rs` 把真实的 `ContextPromptPlugin`、两个目录插件和本插件挂进
同一个运行时，通过 `ContextPromptApi` 组装提示词并断言内容：

| 用例 | 验证 |
|---|---|
| 技能与命令都出现在提示词中，按名称排序 |
| 只挂技能目录时只列技能 |
| 禁用技能后，下一 Turn 提示词中消失 |
| 段落恰好注册一次，且排在环境信息之后 |
