# 斜杠命令（Slash Command）

CodeAgentCore 的斜杠命令**抽象层**。本插件是 `tools-and-extensions` 下的一个
Cordis L2，发布 `codeagent.slash-command.registry`。

它拥有一个注册表和一个分发器，并且**不硬编码任何命令**。功能插件在各自的
`apply` 中注册自己的命令；调用方（HTTP 适配层、客户端 SDK）通过同一个 Service
分发。客户端是否把用户输入转发给这个 Service 由客户端自己决定，不属于本插件。
这使命令面保持开放：未挂载的插件只是什么都不贡献。

## Service

```rust
// 在插件的 apply 中：ctx 是 PluginRunContext。
let registry = ctx.service_snapshot::<SlashCommandRegistryService>()?;

// 贡献一条命令（返回句柄；句柄 drop 时即注销）。
let registration = registry.register(
    "deploy",
    "Deploy the current workspace",
    &["dp"],                 // 可选别名
    Arc::new(DeployHandler),
)?;

// 分发一行原始输入。
let result = registry.dispatch_line("/deploy --force", &ctx).await?;
```

`SlashCommandHandler::execute(&self, raw_args, context)` 返回装箱 Future，
因此 handler 可以存为 `Arc<dyn SlashCommandHandler>`。上下文携带会话 id
和取消令牌。

## 结果

| 变体 | 含义 | 客户端行为 |
|---|---|---|
| `Text(content)` | 直接展示给用户 | 打印；不会发送给模型 |
| `Submit(content)` | 内容作为用户 Turn 接纳 | 服务端通过常规接纳路径提交并返回 `turn_id`；回复经事件流到达 |

设计中的 `Clear` 留作后续工作。

## 错误

| 变体 | 含义 | HTTP |
|---|---|---|
| `Unknown` | 没有该名称的命令或别名 | 404 |
| `Conflict` | 名称或别名已被注册 | 409 |
| `InvalidName` | 名称不是小写的 `[a-z0-9_:-]` | 400 |
| `InvalidArgument` | handler 拒绝了参数 | 400 |
| `Failed` | handler 执行失败 | 500 |

## 从插件中注册

把注册表声明为**可选**依赖，这样注册表未挂载时功能插件仍能正常工作：

```rust
fn inject(&self, _: &Input) -> InjectSpec {
    InjectSpec::none().optional::<SlashCommandRegistryService>()
}

async fn apply(&self, ctx: PluginRunContext, input: &Input) -> Result<(), Error> {
    if let Ok(registry) = ctx.service_snapshot::<SlashCommandRegistryService>() {
        let registration = registry.register(..)?;
        // 把句柄交给一个与 fiber 同寿命的任务；fiber 释放时任务被取消，
        // 句柄随之 drop，命令自动注销。
        let cancellation = ctx.cancellation();
        ctx.spawn_task(async move {
            cancellation.cancelled().await;
            drop(registration);
        })?;
    }
    Ok(())
}
```

注册句柄归插件代次所有；释放插件会自动注销其命令。

## HTTP（bootstrap）

| 方法 | 路径 | 用途 |
|---|---|---|
| `GET` | `/api/v1/slash-command` | 列出已贡献的命令 |
| `POST` | `/api/v1/slash-command/execute` | 分发 `{ line, session_id?, idempotency_key? }`；`Submit` 结果会作为 Turn 接纳，响应携带 `turn_id`。响应丢失后重试时传入同一个 `idempotency_key`，服务端不会重复提交 Turn |

技能和命令资产在 `/api/v1/skill*` 与 `/api/v1/command*` 下有自己的管理端点
（见公开 HTTP 接口）；它们由各自的插件提供，不属于注册表。

## 当前的贡献方

- `skill-management` → 每个技能一条命令：`/<skillname>`（提交正文）
- `skill-management`（命令目录）→ 每个资产一条命令：`/<name>`，子目录构成 `:`
  命名空间（`team/fix.md` → `/team:fix`）

技能目录和命令目录由同一个插件提供，各自每秒轮询自己的目录，随文件出现或
消失注册/注销命令，因此 `/<name>` 无需重启即可跟随文件变化。同名的技能和命令
由注册表保留先登记的一方：技能目录先同步，命令目录后同步。

## 命令名

ASCII 字母（区分大小写）、数字、`-`、`_` 和 `:`（命名空间分隔符），最长 128 个
字符。与文件型资产的名称校验规则一致，所以目录能列出的资产都能注册为斜杠命令。
正是 `:` 让文件型命令能够一一映射到斜杠命令。

## 当前范围

注册表、别名、陈旧安全的 RAII 注销、文本结果、HTTP 分发。
遥测、CapabilityGateway 检查、`Clear`/`ForwardToModel` 结果、异步事件缓存
以及 ACP 的 `session.command` 均为后续工作。
