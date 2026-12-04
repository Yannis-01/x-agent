# Cordis 入门指导书：用 Rust 插件搭建可扩展的 Agent

本书从一个可离线运行的 Agent 开始，带你理解 Cordis 的类型化服务和插件生命周期，再亲手添加一个插件，用依赖撤回测试验证它。只需能读懂 Rust 的结构体、枚举、`Result` 和基本 `async/await`。不用先读其他文档，也不用申请模型密钥。下文命令均在 `CodeAgentCore` 仓库根目录执行；首次构建若依赖未缓存，需要联网下载依赖。

## 1. 先跑通一轮

```powershell
cargo run --locked -p codeagent-tutorial-agent -- --mock
```

程序在临时目录创建 `notes.txt`，不会修改仓库文件。预期轨迹：

```text
skill: safe-edit
search TODO → 找到 notes.txt
read notes.txt → TODO: review this note.
edit TODO → DONE → 替换一次
read notes.txt → DONE: review this note.
final: Updated notes.txt and verified the result.
```

**模型决定下一步，工具实际执行。** 模型只是提出编辑请求，工具才检查路径、替换文本；最后一次回读是成功的证据。**Cordis 负责装配能力，不负责推理。** Mock 只模拟这个演练；换成真实模型后，工具、Skill 和循环仍是同一套。

## 2. 读懂 Cordis 的依赖和生命周期

箭头表示「左边是右边的必需依赖」：

```text
Workspace ──→ FileTools ──┐
SkillCatalog ─────────────┼──→ Agent ──→ Interaction
Model ────────────────────┘
```

| 概念 | 在示例中做什么 |
| --- | --- |
| `Service` | 一项可按 Rust 类型获取的能力，如 `FileTools`。`get::<FileTools>()` 按类型取得句柄，通过 `call` 或 `call_async` 调用。 |
| `Plugin` | 装配能力。例如 `ToolsPlugin` 获取 `Workspace`，构造并发布 `FileTools`。 |
| `prepare` | `PreparedPlugin::prepare` 在挂载之前调用它，把 `Config` 转换为 `Input`。 |
| `inject` | 用 `InjectSpec::none().require::<Workspace>()` 声明必需依赖，不要自行轮询。 |
| `apply` | 依赖就绪后执行。用 `ctx.get()` 取调用句柄，装配依赖快照用 `ctx.service_snapshot()`，用 `ctx.provide(Arc::new(...))` 发布本代能力。 |
| `Runtime` 和 Fiber | 宿主创建运行时，`spawn` 返回 Fiber 句柄；`ready()` 可观察状态，`dispose()` 撤下插件。 |

CLI 故意先挂载 `AgentPlugin`。缺少依赖时它为 `Pending`，不是启动失败；工作区、工具、Skill 与模型就绪后变为 `Active`。撤下工作区，依赖链上的服务会撤回。即使外部仍持有旧 `Arc`，也不能认为它可用：有副作用的服务应保存 `ctx.cancellation()`，检查这一代是否已失效。取消不会回滚已完成的修改，也不保证中断所有同步 I/O。

**不要混淆插件和模型工具。** `FileTools` 是 Cordis 服务，`read` 是模型看到的函数名，`ToolCall::Read` 是解析后的 Rust 请求。加一个模型工具通常只需扩展现有工具服务；当一组能力需要独立配置、复用或生命周期管理时，才单独做插件。

## 3. 沿一次请求读代码

| 阶段 | 文件 | 先看什么 |
| --- | --- | --- |
| 启动 | [main.rs](src/main.rs)、[plugin.rs](src/plugin.rs) | CLI 创建临时工作区；`Publish<T>` 发布已有能力，其他插件按依赖装配。 |
| 组装上下文 | [context.rs](src/context.rs) | 生成 System、匹配的 Skill、用户消息。`safe-edit` 按英文关键词 `edit` 匹配；Skill 是提示文本，不执行其中的命令。 |
| 询问模型 | [model.rs](src/model.rs)、[remote.rs](src/remote.rs) | Mock 与远程模型都返回 `Action::Tool` 或 `Action::Final`；HTTP、SSE 和 JSON 局限于远程适配器。 |
| 执行与反馈 | [agent.rs](src/agent.rs)、[tools.rs](src/tools.rs) | 校验调用 ID，执行类型化工具，把调用和结果配对写回；工具报错也作为结果反馈。单轮最多 8 个模型步骤。 |
| 多轮会话 | [session.rs](src/session.rs) | 会话管理内存历史，终端读写在 CLI，不混入 Agent Loop。 |

| 工具 | 参数 | 边界 |
| --- | --- | --- |
| `list_tree` | `{}` | 列出工作区树，最多检查 128 项，跳过隐藏项和 `target`，不跟随链接。 |
| `search` | `query` | 字面文本检索，返回工作区相对路径，扫描有预算。 |
| `read` | `path` | 读取工作区内 UTF-8 文件，最多 16 KiB。 |
| `edit` | `path`、`old`、`new` | 仅临时演练工作区可写；旧文本须恰好匹配一次，并限制结果大小。 |
| `system_time` | `{}` | 返回宿主机当前 UTC 时间，使用 RFC 3339 格式。 |
| `bash` | `command`；扩展模式另需 `args` | 默认仅 `pwd` 和 `ls`；只读工作区不提供。 |

Skill 可以指导模型回读，但它不是权限机制。路径和权限必须在执行点检查；模型未遵守提示时，检查也应生效。

## 4. 连续对话是怎样装配的

```powershell
cargo run --locked -p codeagent-tutorial-agent -- --mock -i
```

在 `you>` 依次输入 `edit the note`、`check the note again`、`/reset`、`/exit`。第一轮编辑，第二轮复用同一个演练目录。Mock 不理解自然语言追问；验证语义上的记忆要用真实模式。

`InteractionPlugin` 依赖 `Agent`，发布 `Interaction`；`session()` 创建独立会话。每轮带上最近 4 个成功轮次的用户消息、工具调用及结果、最终回复，再按当前任务重算 Skill。失败轮次不入历史，但已执行的工具不回滚。`/reset` 只清历史，不复原文件；`/exit` 或 EOF 结束。`--interactive` 可简写为 `-i`，可搭配 `-p` 提供第一条消息；不加 `-i` 则保持单轮。会话仅在内存，不会自动迁移到新一代 Agent。

## 5. 动手写插件：给 Agent 增加 NotePreview 能力

**目标：**提供独立的预览服务，依赖已有的 `FileTools`，复用路径检查。不需要改 CLI，也不需要模型。以下代码是练习，仓库默认没有 `NotePreview`。文件路径均相对于 `examples/plugins/agent/`。

**第一步：**在 `src/plugin.rs` 追加以下代码。该文件已有需要的导入：

```rust
pub struct NotePreview(Arc<FileTools>);

impl Service for NotePreview {
    const NAME: &'static str = "tutorial.agent.note-preview";
}

impl NotePreview {
    pub fn read(&self) -> io::Result<String> {
        self.0.invoke(&crate::ToolCall::Read {
            path: "notes.txt".into(),
        })
    }
}

pub struct NotePreviewPlugin;

impl Plugin for NotePreviewPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str { NotePreview::NAME }
    fn prepare(&self, _: ()) -> Result<(), Infallible> { Ok(()) }

    fn inject(&self, _: &()) -> InjectSpec {
        InjectSpec::none().require::<FileTools>()
    }

    async fn apply(&self, ctx: ApplyContext, _: &()) -> io::Result<()> {
        let tools = ctx.service_snapshot::<FileTools>().map_err(io::Error::other)?;
        ctx.provide(Arc::new(NotePreview(tools))).map_err(io::Error::other)?;
        Ok(())
    }
}
```

在 `src/lib.rs` 追加 `pub use plugin::{NotePreview, NotePreviewPlugin};`。这里通过 `FileTools` 执行任务；若以后预览服务本身有独立副作用，仿照 `Interaction` 保存并检查自己的代次取消信号。

**第二步：**新建 `tests/note_preview.rs`，测试依赖缺失、就绪以及撤回：

```rust
use codeagent_tutorial_agent::{NotePreview, NotePreviewPlugin, Publish, ToolsPlugin, Workspace};
use cordis_rs::{FiberState, PreparedPlugin, Runtime};

#[tokio::test]
async fn note_preview_follows_tools_lifecycle() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let preview = ctx.spawn(PreparedPlugin::prepare(NotePreviewPlugin, ()).unwrap())
        .await.unwrap();
    assert_eq!(preview.ready().await.unwrap().state, FiberState::Pending);
    assert!(ctx.get::<NotePreview>().is_err());

    let tools = ctx.spawn(PreparedPlugin::prepare(ToolsPlugin, ()).unwrap())
        .await.unwrap();
    let workspace = ctx.spawn(
        PreparedPlugin::prepare(Publish::default(), Workspace::demo().unwrap()).unwrap(),
    ).await.unwrap();
    assert_eq!(preview.ready().await.unwrap().state, FiberState::Active);
    let service = ctx.get::<NotePreview>().unwrap();
    assert_eq!(service.call(|preview, _| preview.read()).unwrap().unwrap().trim_end(), "TODO: review this note.");

    workspace.dispose().await.unwrap();
    assert_eq!(preview.ready().await.unwrap().state, FiberState::Pending);
    assert!(ctx.get::<NotePreview>().is_err());
    assert!(service.call(|preview, _| preview.read()).is_err());
    preview.dispose().await.unwrap();
    tools.dispose().await.unwrap();
}
```

**第三步：**回到仓库根目录运行（只有创建了测试文件才有该测试目标）：

```powershell
cargo fmt -p codeagent-tutorial-agent
cargo test --locked -p codeagent-tutorial-agent --test note_preview
```

验收：没有依赖时找不到服务；工作区就绪后能读到预期文本；撤下工作区后不仅查不到服务，事先拿到的旧句柄也不能继续读。复杂插件也沿用这个顺序：**定义契约 → 声明依赖 → 发布服务 → 验证撤回。**

## 6. 连接真实模型与宿主工具

### 使用真实模型

远程模式通过 HTTPS 向 `https://ai.common.plus/v1/responses` 发送 OpenAI Responses API 请求，模型名为 `gpt-6.2-sol`。通过 `--token` 传入新密钥：

```sh
cargo run --locked -p codeagent-tutorial-agent -- --token "YOUR_NEW_TOKEN"
```

`--token` 优先于环境变量。命令行参数可能出现在终端历史或进程列表；如不希望直接传参，可通过环境变量 `CODEAGENT_TUTORIAL_API_KEY` 注入密钥，再不带参数运行。不要把密钥写入源码或提交。远程模式会把演练任务、匹配的教程 Skill 和临时文件工具结果发给配置的服务；默认文件工具不会扫描真实仓库。远程模型决定是否调用工具及调用顺序，不保证与 Mock 轨迹一致。适配器每轮只接受一个标准函数调用，校验工具名和参数，并保留模型的调用 ID。每次请求最长等待 60 秒；HTTP 错误报告模型、端点、状态码和可用的请求 ID，不输出服务器错误正文。运行结束可清除该环境变量。


### 输入自己的任务

用 `-p`（或 `--prompt`）传入用户消息。包含空格时用引号包起来：

```powershell
cargo run --locked -p codeagent-tutorial-agent -- --token "YOUR_NEW_TOKEN" -p "读取 notes.txt 并总结，不要修改文件。"
```

省略 `-p` 时仍运行默认的 TODO 演练。真实模式会把这条消息发给模型网关，请勿输入密钥或敏感信息。默认文件工具只操作临时演练目录。`--mock` 只执行预设逻辑，不理解任意指令；`--check-model` 使用固定探测消息，不能与 `-p` 同用。

### 用真实模型试一次追问

```powershell
cargo run --locked -p codeagent-tutorial-agent -- --token "YOUR_NEW_TOKEN" --interactive
```

`-i` 是 `--interactive` 的简写。出现 `you>` 后输入消息并回车，例如先输入「读取 notes.txt」，再输入「上一个文件里有什么待办？」。可用 `-p` 提供第一条消息；无 `-i` 仍是单轮模式。输入 `/reset` 清除会话历史（不会撤销临时文件的修改）；输入 `/exit` 或发送 EOF 退出。

`InteractionPlugin` 在 `inject` 中依赖 `Agent`，发布 `Interaction` 服务；每次调用 `session()` 获得独立的内存历史。每轮发送最近 4 个成功轮次的用户消息、回复和工具调用结果，重算当前轮 Skill。失败轮次不写入历史，但此前执行过的工具不会回滚。终端循环放在 CLI，插件本身不读取 stdin；Agent 服务失效后，旧会话不能再继续。真实模式会把保留的历史发给网关，Mock 只演示流程。



### Bash 工具示例

默认只允许 `pwd` 和 `ls`。显式加上 `--allow-host-bash` 后，模型可调用宿主机 PATH 中已安装的命令行工具。Windows 使用 Git for Windows 的 Bash，需将 Git 加入 PATH。

```powershell
cargo run --locked -p codeagent-tutorial-agent -- --token "YOUR_NEW_TOKEN" --allow-host-bash -p "用 bash 运行 git --version"
```

扩展模式分别传入 `command` 和 `args`，不拼接为 Shell 命令行。合并返回标准输出和标准错误并附退出状态，输出限制 16 KiB，主进程超时 10 秒。子进程使用精简环境，不直接继承模型 token。

**这不是沙箱。** 临时目录只是起始位置，工具可按当前用户权限访问宿主机文件和网络，输出会发给模型网关；超时不保证终止所有后代进程。只在信任模型和输入时开启。


## 7. 从这个示例扩展到复杂 Agent

| 下一步 | 改动位置 | 如何验收 |
| --- | --- | --- |
| 增加一个模型工具 | 在 `tools.rs` 扩展 `ToolCall` 和执行逻辑；在 `remote.rs` 同步工具定义、解析及历史序列化。 | 测试正常调用、非法参数、权限拒绝和调用结果配对。 |
| 新增检索或审计插件 | 先定义类型化 `Service`，业务实现独立，`plugin.rs` 负责注入与发布。 | 覆盖先挂消费者、后补依赖，以及依赖撤回。 |
| 更换模型或协议 | 保持 `Action` 契约，把协议、取消与错误处理留在模型边界。 | 先用固定响应测文本、工具调用、拒绝和截断，再做网关探测。 |
| 实现持久会话或多人使用 | 从 `session.rs` 抽出存储，隔离会话，裁剪历史时保留完整的工具调用和回执。 | 测试重启恢复、会话隔离、失败轮次不入库。 |
| 连接真实开发环境 | 先定义宿主能力，再接入策略、审批、隔离执行和审计。 | 测试拒绝、超时和取消；不要把临时目录或提示词当成沙箱。 |

本示例使用教程自己的 `Message`、`ToolCall` 和 Agent Loop，工具也由教程的运行时装配。生产 Agent Runtime 位于 `codeagent-plugin-agent-runtime`。

## 8. 回归验证

```powershell
cargo test --locked -p codeagent-tutorial-agent
python -B scripts/check_test_layout.py
```

[集成测试](tests/agent.rs)覆盖生命周期、Mock 工具闭环、交互和权限；[协议单元测试](tests/unit/remote.rs)覆盖工具解码和 SSE。测试放在 `tests/`，不在生产源码里内联测试用例。插件停在 `Pending` 时先沿第 2 节依赖图检查提供者；Windows 无法替换 exe 时先用 `/exit` 退出旧交互实例；`model step N` 表示本轮第 N 次模型调用，可据此定位是首个请求还是工具执行后的请求。
