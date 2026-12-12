# 扩展上下文（extension-context）

把可用的技能与命令目录、已连接的 MCP 服务器和可以派发的子代理作为静态附件
注入每次请求，让模型发现 `/名称` 形式的扩展、MCP 工具的名称形式，以及有哪些
子代理可以委托。

本插件是 `tools-and-extensions` 下的一个 Cordis L2。它自身不拥有状态，只做
一件事：向 `ContextAttachmentsService` 注册一个静态附件段，附件段在每次组装
请求时重新求值，读出当前可调用的扩展。

```text
skill-management    ──publish──▶ SkillCatalogService ───┐
command-management  ──publish──▶ CommandCatalogService ─┼──▶ extension-context ──register_static_section──▶ ContextAttachmentsService
slash-command       ──publish──▶ SlashCommandRegistryService ─┘
mcp                 ──publish──▶ McpService ─────────────┤
subagent-management ──publish──▶ SubagentCatalogService ─┘                                            ▲
                                                                                              每次请求组装时求值
```

## 注入方式

注入分两步，对应附件服务的两个注册入口：

| 步骤 | 调用 | 说明 |
|---|---|---|
| 1 | `register_attachment_serialize_service` | 为技能清单（`skill_listing`）登记序列化服务，把清单文本转换成一条用户侧的文本消息 |
| 2 | `register_static_section` | 登记名为 `available_extensions` 的静态附件段，每次请求产出一个 `skill_listing` 文本附件 |

附件段在每次请求组装时重新求值，不写入会话，因此恢复会话时不会在历史里插入
重复的附件消息。

渲染结果是一个稳定的列表，按名称排序。没有可用扩展时不产出附件：空的附件
会给每次请求增加一条空消息。

```text
可用扩展（技能与命令）。调用方式：在输入中以 `/名称` 单独一行引用，正文会作为你的下一条指令载入。
- `/deploy`: Ship the workspace
- `/review`: Review a change
- `/team:fix`: Fix an issue

已连接的 MCP 服务器。它们的工具已经在可用工具里，名称以 `mcp__<服务器名>__` 开头：
- `filesystem`：16 个工具

可用子代理。一项任务可以交给子代理在独立的上下文里完成，并且下面有合适的子代理时，
调用 Agent 工具，subagent_type 填写它的名称，名称区分大小写。……
- `general-purpose`: 通用子代理。……
- `reviewer`: Reviews a change
```

## 列表的来源

索引优先取自斜杠注册表：注册表对同一个名称只保留一个处理器，所以它列出的
就是实际可调用的命令。技能和命令可能同名，直接合并两个目录会描述一个不会
被执行的资产。

只有未挂载注册表时，才退回到合并两个目录；回退路径只列出**已启用**的技能。

子代理清单取自子代理目录的 `list()`：内置、插件、项目级和用户级的定义都在
目录里，同名时只有裁决后胜出的一个出现。插件携带的子代理名称是 `插件名:名称`。
`mode` 为 `primary` 的定义不能作为子代理派发，不列出。名称原样保留，派发时按
名称精确查找。每条描述最多 250 个字符，整段子代理清单不超过 4000 个字符。

## 依赖

| Service | 级别 | 用途 |
|---|---|---|
| `codeagent.context.attachments` | 可选 | 注册目标；未挂载时插件不注册任何内容 |
| `codeagent.slash-command.registry` | 可选 | 索引的首选来源 |
| `codeagent.skill.catalog` | 可选 | 技能来源，仅回退路径使用 |
| `codeagent.command.catalog` | 可选 | 命令来源，仅回退路径使用 |
| `codeagent.mcp` | 可选 | 已连接的 MCP 服务器摘要 |
| `codeagent.subagent.catalog` | 可选 | 可以派发的子代理 |

六个都是可选依赖，都在激活时取得句柄，所以宿主要先挂载它们，再挂载本插件：
缺少附件服务时无事可做；缺少注册表时退回到两个目录；缺少某个目录时只列另一
个；缺少 MCP 服务或子代理目录时，清单里没有对应的那一段。

## 注册句柄的生命周期

`AttachmentSectionHandle` 只是 `{ id }`，不是 RAII 句柄：drop 它不会注销附件段。
本插件把句柄保存在一个与 fiber 同寿命的任务里，取消时显式调用
`unregister_static_section`。如果任务没有被取消就被丢弃（例如直接 drop 整个
运行时），注销不会执行。

序列化服务按提供方类型登记，且不允许覆盖。本插件遇到“已经登记”时按已处理
对待，不视为错误。

## 测试

```powershell
cargo test -p codeagent-plugin-extension-context
```

`tests/plugin.rs` 把附件服务、来源（注册表或两个目录）和本插件挂进同一个
运行时，通过 `ContextAttachmentsApi::static_attachments` 收集一次并断言内容。
附件服务使用一个只实现本插件所用入口的测试替身：真实的附件服务需要会话服务，
而技能列表的注入不读写会话。

| 用例 | 验证 |
|---|---|
| 技能与命令都作为附件出现在每次请求中，按名称排序 |
| 只挂技能目录时只列技能 |
| 没有任何扩展时不产出附件 |
| 禁用技能后，下一次请求的附件中消失 |
| 登记的序列化服务产出一条用户侧文本消息 |
| 附件段以 `available_extensions` 注册，且只注册一次 |
| 序列化服务为 `skill_listing` 登记；同一提供方类型再次登记被拒绝 |
| 子代理列在扩展清单之后；内置子代理和本地定义都在清单里，名称原样保留 |
| 没有其他扩展时，子代理清单单独成为附件 |
| 新建定义文件、登记或撤销一个来源后，下一轮请求的清单随之变化 |
| 子代理目录没有挂载时，清单里没有子代理这一段 |
| 挂载注册表时，同名条目只列实际可调用的那一个 |
