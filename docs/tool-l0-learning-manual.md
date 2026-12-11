# Tool L0 代码学习手册

本手册面向 `tools-and-extensions` 域的五个 L2 插件：`tool-runtime`、`tool-fs`、`tool-fs-search`、`tool-shell`、`tool-ask-user`。目标是理解一次工具调用从注册到返回结果的真实路径，并能独立跑通和调试对应的集成测试。

核对日期：2026-12-04。基准提交：`upstream/master@9d156c98`（已合入 S0 骨架、S1 runtime、S2 fs、S4 shell），`tool-fs-search` 与 `tool-ask-user` 的实现分别在 `origin/codex/tool-l0-fs-search-l2@2e5c2528`、`origin/codex/tool-l0-ask-user-l2@6d0349bc`，尚未合入 master。文中标有“分支”的路径只在这两个分支上存在。

## 0. 先确认代码基线

| 内容 | 位置 | 状态 |
| --- | --- | --- |
| 五个 crate 的骨架与 catalog | `contracts/core-plugins.json`、`scripts/generate_core_plugin_catalog.py` | 已合入 |
| `tool-runtime`（原 `tool-execution` 改名） | `crates/core/plugins/tools-and-extensions/tool-runtime/` | 已合入 |
| `tool-fs`（Read/Write/Edit） | `crates/core/plugins/tools-and-extensions/tool-fs/` | 已合入 |
| `tool-shell`（Bash/PowerShell 前台） | `crates/core/plugins/tools-and-extensions/tool-shell/` | 已合入 |
| `tool-fs-search`（Glob/Grep） | 同目录，分支 | 待合入 |
| `tool-ask-user`（AskUserQuestion） | 同目录，分支 | 待合入 |
| 启动时挂载 runtime | `crates/core/bootstrap/src/service/runtime_plugins/tool_runtime.rs` | 仅在 fork 的 master 上，未进 upstream |

三个容易踩的坑：

1. `Cargo.lock` 里的 crate 名是 `codeagent-plugin-tool-runtime`，但 Rust 代码里的契约 crate 仍叫 `tool_execution_contracts`（它来自 CodeAgentContracts 仓，没有改名）。不要把两者混为一谈。
2. 启动挂载那行 import 曾经写成 `codeagent_plugin_tool_execution`，改名后编译失败。`80cb2e58` 已改成 `codeagent_plugin_tool_runtime`。如果你在别的分支看到同样的报错，按这个改。
3. `docs/permission-framework.md` 第 7 行说“仓库里的工具插件目前还没有实现发出这两个事件的运行时宿主”。这句话对 upstream/master 仍成立（启动挂载没合进去），但对你的 fork master 已经过期。

## 1. 代码地图

```text
crates/core/
  contracts/
    core-plugin-catalog/        # 由 contracts/core-plugins.json 生成，descriptor.rs 用 plugin_id 查找
    shell-contracts/            # ShellKind/ShellRequest/ShellExecutor + Service 槽（Core 本仓）
    subprocess-contracts/       # SubprocessExecutorService（Core 本仓）
    ask-user-contracts/         # 分支：QuestionService、QuestionExchange（Core 本仓）
  plugins/tools-and-extensions/
    tool-runtime/               # 通用运行时：注册、准备、瀑布、执行、通知
    tool-fs/                    # Read / Write / Edit
    tool-fs-search/             # Glob / Grep（分支）
    tool-shell/                 # Bash / PowerShell + ShellExecutorPlugin
    tool-ask-user/              # AskUserQuestion + QuestionProviderPlugin（分支）
  plugins/infrastructure/
    fs/                         # FileSystemService 的真实实现
    local-subprocess-executor/  # 真实创建 OS 进程
  bootstrap/                    # fork master 上在启动时挂载 ToolRuntimeProviderPlugin
```

依赖方向只有一条：具体工具依赖 runtime 和契约，runtime 不认识任何具体工具。

## 2. 第一条链：Read

从 [read_utf8.rs](../crates/core/plugins/tools-and-extensions/tool-fs/src/read_utf8.rs) 的 `definition()` 开始。它构造一个 `ToolDefinition`，包含五部分：

| 部分 | Read 的取值 | 作用 |
| --- | --- | --- |
| name | `"Read"` | 模型看到的工具名 |
| input_schema | `file_path` 必填，`offset`/`limit`/`pages` 可选 | 声明参数形状，`additionalProperties: false` |
| executor | 闭包，调用 `execute()` | 真正干活，返回 `ToolBodyOutput` |
| output_descriptor | `describe()` | 把 raw 输出投影成 `ToolResult` |
| with_effect | `ReadOnly` | 可信的副作用声明，权限判断会用 |

`executor` 和 `output_descriptor` 分开，是这套设计里最值得先理解的一点。executor 产出领域原始值（这里是带行号的文本和行数），descriptor 负责把它变成调用方看到的 `content`、`structured`、`is_error`。Runtime 只认识 `ToolResult`，不认识“文件”或“搜索结果”。

### 2.1 注册：插件只做一件事

[plugin/read_utf8.rs](../crates/core/plugins/tools-and-extensions/tool-fs/src/plugin/read_utf8.rs) 的 `apply()` 只有四步：取 `ToolRuntimeService` 和 `FileSystemService` 快照、调用 `definition()`、`runtime.register()`、把注销动作交给 `context.defer()`。工具插件不负责权限规则、审批交互或进程管理。

`ReadUtf8Config` 里有两个字段需要解释：

- `required_rewrite`：组合根先在 Runtime 上安装一个输入改写器，再把回执塞进来。Read 用它把 `~/x` 展开成绝对路径、把 `offset`/`limit` 补默认值。改写发生在 prepare 阶段，结果被冻结，后面的 before/ask/guard 看到的都是同一份。
- `required_before`：组合根安装一个 before 策略，Read 用它做 KIA 检查，并为网络路径（UNC）声明一次询问。`registration_ref` 是一个 `OnceLock`，注册完成后才填入，所以策略只匹配自己这个注册，同名工具无法借用。

### 2.2 执行：目录授权在权限模块

`execute()` 的顺序是：解析冻结后的参数 → 构造 `FileControl` → KIA 检查 → 解析真实路径 → 再做一次 KIA 检查 → 拒绝媒体格式 → `fs.read_text()`。

文件工具自己不判断目标路径是否在允许的目录里。目标路径由工具注册时声明的 `subject_path` 交给权限模块，由权限模块按会话的工作目录、`/add-dir` 追加的目录和规则决定允许、拒绝还是询问。这样追加的目录对文件工具立即生效，`External_directory_read`、`External_directory_write` 规则也对文件工具起作用。

工具保留的检查是：KIA 拒绝在任何文件系统操作之前生效，KIA 的 Pass 不构成授权；本地路径解析后如果指向网络位置，仍然拒绝。`read_kia_deny_precedes_every_fs_operation` 验证前者，`read_is_not_bounded_by_a_tool_side_directory_check` 验证工具不再因为目录拒绝。

## 3. Runtime：一次调用的十二个阶段

[engine.rs](../crates/core/plugins/tools-and-extensions/tool-runtime/src/runtime/engine.rs) 的 `work()` 是整个系统的主干。它按 `RuntimeOperationStage` 的顺序推进，每个阶段都记录到可观测性事实里：

```text
Resolve        按名字和调用者 scope 找到注册项
Rewrite        运行该定义要求的输入改写器，冻结 effective_arguments
Schema         校验 JSON Schema 子集
ValidateInput  运行定义自带的 with_validate_input
Mode           计算 Parallel 或 Exclusive
Before         公共 before 瀑布，任何监听器都可以收紧决定
Ask            before 返回 Ask 时进入，等待审批回复
Guards         注册到该定义上的 deny-only 守卫
Execute        running 通知 → around/delegate → body
DescribeOutput output_descriptor 把 raw 转成 ToolResult
After          after 策略治理输出
Freeze         冻结结果，后续 invoke 返回同一份
```

三个设计要点：

**before 是公共事件，不是注册回调。** 权限插件监听 `tool.execute.before`，通过 `Listener<ToolBeforeEvent>` 接入，Runtime 用 `restrict()` 合并所有 verdict，顺序是 Deny > Ask > Allow。一个监听器返回 Allow 不能抹掉另一个监听器的 Deny。

**Ask 阶段没有处理器就是 Unavailable。** 如果 before 返回 Ask 但没人监听 `tool.execute.ask`，调用以 `ToolRuntimeError::Unavailable` 结束，不会降级成 Allow。`real_before_policies_observe_the_same_frozen_input_and_ask_never_starts_rg` 这个测试专门验证了这一点，同时断言 rg 进程根本没启动。

**结果只冻结一次。** `DescribeOutput` 之后结果进入 `Freeze`，两个等待者拿到的 `Arc<ToolInvocationResult>` 是同一个对象。runtime 的 `arbitrary_raw_value_is_described_once_before_the_same_frozen_result` 测试用计数器证明 body 和 descriptor 各只执行一次。

## 4. 第二条链：Glob

Glob 比 Read 多一层：它要启动外部进程。路径是 `GlobPlugin` → `glob::definition()` → body → `search.rs` → `SubprocessExecutorService` → `LocalSubprocessExecutor` → `rg`。

`tool-fs-search/src/glob.rs` 里的 `GlobOptions`（分支）里的字段全部来自可信装配，模型只能提供 `pattern` 和 `path`。`program` 是 rg 的路径，`cwd` 是绝对工作目录，`deny_globs` 是锚定在 cwd 上的排除规则，模型改 path 不会改变它们的锚点。

测试 `tool-fs-search/tests/glob.rs`（分支）分两组：一组用假引擎验证参数冻结、deny 规则、截断和错误结构；另一组用真实 rg 验证排序、隐藏文件和 ignore 规则。真实 rg 那组要求 `PATH` 里能找到 `rg`，否则在 `support/glob.rs` 的 `rg()` 里直接 panic。

## 5. 第三条链：Bash

[foreground.rs](../crates/core/plugins/tools-and-extensions/tool-shell/src/foreground.rs) 是 Bash 和 PowerShell 共用的机制层。`execute()` 构造 `ShellRequest`，交给 `ShellExecutorService`，然后用 `tokio::select!` 同时等三件事：进程返回、代次取消、调用截止时间。

`shell.rs` 里的 `LocalShellExecutor` 负责把请求翻译成 `SubprocessSpec`：解释器参数、合并 stdout/stderr、把取消令牌接到子进程。它从不直接 `Command::new`，进程所有权在 `LocalSubprocessHost`。

[bash_foreground.rs](../crates/core/plugins/tools-and-extensions/tool-shell/tests/bash_foreground.rs) 的第一个测试真的执行了一条 `printf ...; exit 7`，断言退出码、合并后的 stdout 和 `is_error`。`shell_cancellation.rs` 让脚本写一个标记文件后进入死循环，测试等到标记出现再取消，验证进程树被真正终止。

## 6. 第四条链：AskUserQuestion

这条链的特点是工具本身要等外部输入。`tool-ask-user/src/ask_user.rs`（分支）的 `execute()` 把表单整理成 `QuestionRequest`，调用 `questions.ask(...)`，拿到一个 `QuestionFuture`。

`QuestionService` 由同 crate 的 `QuestionProviderPlugin` 发布，实现是 `tool-ask-user/src/questions.rs`（分支）里的 `LocalQuestionExchange`：每次 ask 创建一个 `oneshot` 通道，把 sender 存进 pending 表；`reply()` 取出 sender 发送结果，等待者的 Future 被唤醒。

`tool-ask-user/tests/ask_user_question.rs`（分支）的测试扮演用户：先 `prepare` 拿到回执，`invoke` 得到一个 future，然后从 `QuestionService` 列出 pending 请求并 `reply()`，最后断言工具返回的 `answers` 和 `annotations`。

注意 `AskUserQuestion` 的执行模式是 `Exclusive`，而 Read 和 Glob 是 `Parallel`。等待用户期间不应该有其他工具并发执行。

## 7. 测试地图

| crate | 文件 | 验证内容 | 是否需要外部依赖 |
| --- | --- | --- | --- |
| runtime | `tests/plugin.rs`、`text_tool_catalog.rs` | 目录发布与撤回、文本 MVP | 无 |
| runtime | `tests/tool_gateway.rs` | 网关代次、重启后拒绝新调用 | 无 |
| runtime | `tests/unit/runtime/*` | registry、engine、progress 的内部行为 | 无 |
| fs | `tests/read_utf8.rs`、`write.rs`、`edit.rs` | 真实 Runtime + 内存 FS 上的完整调用 | 无 |
| fs-search | `tests/glob.rs`、`grep_*.rs` | 真实 Runtime + 真实 rg | 需要 `rg` 在 PATH |
| shell | `tests/bash_foreground.rs` 等 | 真实 Runtime + 真实子进程 | 需要本机有 bash 或 pwsh |
| ask-user | `tests/ask_user_question.rs`、`question_service.rs` | 真实 Runtime + 真实 QuestionService | 无 |
| permission | `permission_tool_runtime.rs`、`plan_mode_tools_runtime.rs` | 权限/审批插件挂在真实 Runtime 的 before/ask 瀑布上 | 无 |

所有这些测试都不经过模型，也不经过 HTTP。它们证明的是“插件挂在真实 Runtime 上行为正确”，不证明五个插件同时挂在一个 Runtime 上互不干扰。

## 8. 运行与调试

```sh
# 五个 crate 的集成测试
cargo test --locked -p codeagent-plugin-tool-runtime -p codeagent-plugin-tool-fs -p codeagent-plugin-tool-shell
# 分支合入后再加 fs-search 和 ask-user

# 只跑一个用例
cargo test --locked -p codeagent-plugin-tool-fs --test read_utf8 read_normalizes -- --exact --nocapture
```

三个调试要点：

1. **Glob 的真实 rg 测试需要 `rg` 在 PATH 里。** RustRover 的运行配置默认不继承终端 PATH，需要在 Run Configuration 的 Environment variables 里补上 `rg` 所在目录。
2. **测试里的 deadline 是真实时间。** 调试器暂停时墙钟仍在走，在 `.await` 上停留超过几秒就会让调用超时。需要长时间单步时，先在本地临时放宽 fixture 的 deadline。
3. **异步断点会反复命中同一行。** `let outcome = service.invoke(prepared).await` 在 Future 被多次轮询时会多次停下，这不代表工具被执行了多次。看结果要等到 `invoke` 返回之后。

## 9. 练习

1. 在 `tool-fs/tests/read_utf8.rs` 里加一个用例：`offset` 超过文件行数时断言返回空内容且 `lines_read` 为 0。先猜 `execute()` 会走哪个分支，再运行验证。
2. 把 `read_kia_deny_precedes_every_fs_operation` 里的 `f.fs.reads` 断言改成 `0`，运行，解释为什么 KIA 拒绝时 `reads` 和 `resolves` 都是 0。
3. 在 `tool-runtime/tests/unit/runtime/engine.rs` 附近找一个能观察到 `DescribeOutput` 阶段的位置，说明为什么 descriptor 不会被调用两次。
4. 给 `tool-shell` 的 Bash 定义加一个新的输入校验（比如禁止命令里出现 `rm -rf`），先改 `foreground.rs` 的 `parse()`，再补一个测试，最后确认 `cargo test -p codeagent-plugin-tool-shell` 全绿。
