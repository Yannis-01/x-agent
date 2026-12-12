# 技能与命令：文件头里的钩子、路径条件和内联命令

本文说明技能和命令的三个字段在运行时的行为：`hooks`、`paths`（仅技能）和 `shell`。
字段的写法见各个模块的代码说明（`codeagent_extension_assets::policy`）。

## 1. `hooks`：文件头里的钩子

技能或命令的文件头可以声明钩子，写法与设置文件里的钩子相同：

```yaml
hooks:
  PreToolUse:
    - matcher: Bash
      hooks:
        - type: command
          command: python3 -m hook_processor
          once: true
```

| 方面 | 行为 |
|---|---|
| 何时登记 | 技能或命令在某个会话里被加载时：用户输入 `/名称`，或者模型通过 Skill 工具加载 |
| 登记到哪里 | 加载它的那个会话。其他会话不受影响 |
| 有效多久 | 会话期间一直有效。`once: true` 的钩子在第一次成功执行之后由钩子模块移除 |
| 重复加载 | 同一个技能在同一个会话里不重复登记。钩子内容变化之后，先撤销旧的登记，再登记新的 |
| 事件的名称写错 | 被忽略，不报告错误 |
| 钩子插件没有挂载 | 不登记，记一条警告，不影响技能或命令的加载 |

钩子的来源记为“来自文件头”，登记的来源编号是 `skill:<名称>` 或 `command:<名称>`，
基准目录是技能或命令所在的目录。

实现见 `skill_command_contracts::frontmatter_hooks`。加载时登记的接口是
`SkillCatalogService::load_for_session` 和 `CommandCatalogService::load_for_session`。

## 2. `paths`：路径条件

技能的文件头写上 `paths` 之后，它成为**条件技能**：

```yaml
paths:
  - src/**/*.rs
```

| 方面 | 行为 |
|---|---|
| 激活之前 | 不出现在斜杠命令的补全列表、给模型的清单和技能搜索的结果中，也不能被用户或模型加载 |
| 激活之后 | 与普通技能相同 |
| 怎样激活 | 读写文件的工具（`Read`、`Edit`、`Write`）开始执行时，被操作的文件与任一模式匹配 |
| 有效多久 | 激活之后一直可用，直到进程结束。激活状态只保存在内存里 |
| 模式的写法 | 与 `.gitignore` 相同，相对于进程的工作目录。支持 `src/**/*.rs`、`*.toml` 和 `docs/` 这样的写法 |
| 模式无法解析 | 整个字段被忽略，技能按普通技能处理 |
| 管理接口 | 技能列表照常列出条件技能，可以查看和禁用 |

新增的条件技能最迟在 5 秒之后参与匹配，这是待激活清单的缓存时间。激活之后，斜杠
命令最迟在一秒之后出现。

实现见技能模块的 `SkillCatalog::activate_for_paths`。调用方通过
`SkillCatalogService::list_available` 取得当前可以使用的技能；`list` 和 `list_at`
返回全部技能。

## 3. `shell` 和内联命令

技能和命令的正文可以嵌入命令，加载时执行，输出替换命令本身：

```markdown
当前分支是 !`git branch --show-current`。

```!
git log -3 --oneline
```
```

| 方面 | 行为 |
|---|---|
| 写法 | 行内：`` !`命令` ``，`!` 必须位于行首或空白字符之后。代码块：以 ```! 开头的围栏代码块 |
| 用哪个 shell | 文件头的 `shell` 字段，取值 `bash` 或 `powershell`；没有写时使用 bash |
| 在哪里执行 | 在技能或命令所在的目录中，每条命令最多执行 60 秒，输出最多保留 30000 字节 |
| 执行的顺序 | 按出现的顺序依次执行 |
| 命令失败 | 退出码不是 0、超时或者被取消时，这次调用失败，提示中带有命令和原因 |
| 开关 | 默认关闭。配置项 `allowInlineShellInSkills` 为 `true` 时才执行 |

开关关闭时，正文带有内联命令的技能或命令不能被加载，提示中说明需要打开配置项。
技能和命令可能来自不受信任的来源，打开开关之前应当确认信任这些来源。配置项写在
用户级的 `settings.json` 或项目级的 `.cac/settings.json` 里，与 `skillSearchEnabled`
相同。

命令由命令执行模块的服务执行（`codeagent.shell.executor`），技能和命令的模块不启动
进程。实现见 `skill_command_contracts::inline_shell`。

## 4. 仍然等待其他模块的字段

`allowed-tools`、`disallowed-tools`、`model`、`effort`、`context`、`agent` 已经解析，
但要等对话运行时、权限和子代理派发模块提供能力之后才能生效。调用点在代码里标有
`TODO(其他模块)`。
