# Bash 工具测试用例逐步解析

本文逐行拆解 `tool-shell` 的集成测试：每个用例怎么装配、调用走到哪些代码、每条断言在证明什么。目标是读完之后能独立修改或新增一个用例。

核对基准：`master`，`crates/core/plugins/tools-and-extensions/tool-shell/`。所有路径都相对这个 crate。

## 1. 文件总览

```text
tests/
  support/
    fixture.rs            # 装配脚手架：runtime、subprocess、shell、工具、策略替身
    shell_environment.rs  # 临时目录 + 在本机找 bash/pwsh 解释器
  bash_foreground.rs      # 5 个 Bash 主路径用例
  powershell_foreground.rs# 4 个 Windows 用例 + 1 个跨平台用例
  shell_cancellation.rs   # 2 个取消用例
  shell_output_limit.rs   # 2 个输出截断用例
  plugin.rs               # 1 个：ShellExecutorService 发布与退役
  contract.rs             # 1 个：Factory 拒绝外部组件
  unit/foreground.rs      # 1 个：退出码解释不能跨解释器借用
```

运行方式：

```sh
cargo test --locked -p codeagent-plugin-tool-shell
```

Windows 上要求 `PATH` 里有 `git.exe`，fixture 会从它反推 `..\bin\bash.exe`；PowerShell 固定用 `SystemRoot\System32\WindowsPowerShell\v1.0\powershell.exe`。Linux 上直接找 `bash`，有 `pwsh` 就多跑一组。

## 2. 装配：`Fixture::assemble()`

每个用例第一步都是 `Fixture::configured(kind, adjust, policy)` 或它的变体。`assemble()` 是整组测试的核心，它模拟了生产环境里组合根要做的事，一共七步。

### 2.1 创建临时工作目录

```rust
let root = ShellTestDirectory::create();
```

在 crate 下的 `tmp/` 里建一个 `shell-<pid>-<seq>-<nanos>` 目录。`Drop` 时 `remove_dir_all`，并断言它的父目录就是那个 `tmp/`，防止误删。后面的 cwd 断言、`leaked.txt` 检查都基于这个目录。

### 2.2 构造 Runtime 并决定是否声明必需策略

```rust
let policy_id = ToolPolicyId::new();
let authority = ToolAuthority::new();
let host_required = if declare_policy { vec![policy_id.clone()] } else { vec![] };
let host = ToolRuntimeHost::new(authority.verifier(), limits(), Handle::current(), recorder())
    .unwrap()
    .with_required_before(host_required)
    .unwrap();
```

`declare_policy` 由调用方控制：`configured()` 在 `policy.is_some()` 时为 true，`missing_policy_for()` 强制为 true 但不安装策略。这个开关是第 4 个用例的关键。

`limits()` 是一份收紧的 `ToolRuntimeLimits`（`max_active: 8` 等），`recorder()` 是内存里的 `OperationRecordsHost`。然后：

```rust
let runtime_owner = context.spawn(PreparedPlugin::prepare(ToolRuntimeProviderPlugin, host)?).await?;
let service = lookup::<ToolRuntimeService>(&context)?;
```

这一步之后，Runtime 的十二个阶段就位，但目录里还没有任何工具。

### 2.3 挂真实进程底座

```rust
let native = LocalSubprocessHost::new(LocalSubprocessHostConfig {
    capacity: 8.into(),
    retirement_observation_timeout: Duration::from_secs(5),
    post_kill_confirmation_timeout: Duration::from_secs(3),
})?;
let subprocess_owner = context.plugin(LocalSubprocessExecutorPlugin, native.executor()).await?;
```

`LocalSubprocessHost` 是真正 `Command::new` 的地方。`f.native` 留在 fixture 里，取消用例后面会用 `f.native.snapshot().occupied` 检查槽位是否归还。

### 2.4 挂 Shell 服务

```rust
let programs = programs();   // 从 PATH 找 bash 和 pwsh
let mut shell_config = ShellExecutorPluginConfig {
    shell: ShellExecutorConfig {
        bash: ...,
        powershell: ...,
        termination_grace: Duration::from_millis(50),
    },
    max_in_flight: 8.into(),
    retirement_observation_timeout: Duration::from_secs(4),
};
let mut options = ShellForegroundOptions {
    cwd: root.path().to_owned(),
    env: Default::default(),
    output_limit_bytes: 65_536.into(),
};
adjust(&mut options, &mut shell_config);   // 用例注入点
let shell_owner = context.plugin(ShellExecutorPlugin, shell_config).await?;
```

`adjust` 是用例改配置的唯一入口：第一个用例用它塞环境变量，输出截断用例用它把上限改成 7 或 1。

### 2.5 安装输入改写器

```rust
let rewrite = install_rewriter(&context, authority.root_scope(), kind).await;
```

内部调用 `bash_rewriter()` 或 `powershell_rewriter()`，用测试插件 `CaptureRewriter` 包一层 `ToolInputRewriterPlugin::install_owned()`，把注册回执通过 `Arc<Mutex<Option<..>>>` 传出来。这个回执下一步要塞进工具配置。

改写器做的事在 `foreground::prepare()` 里：解析输入、校验 `command` 非空且不超过 10000 字符、拒绝 `dangerouslyDisableSandbox: true`、把 `timeout` 补成默认 120000 并封顶 600000、输出一份冻结的 JSON。这份 JSON 就是后面 before 策略和 body 看到的 `effective_arguments`。

### 2.6 安装 before 策略替身

```rust
if policy.is_some() {
    install_before(&context, authority.root_scope(), policy_id, seen, decision).await;
}
```

`CaptureBefore` 是一个测试插件，它安装一个真实的 `ToolBeforePolicyPlugin`，evaluator 做两件事：

```rust
seen.lock().unwrap().push(input);           // 记录策略看到的输入
let decision = decision.lock().unwrap().clone();
Box::pin(async move { Ok(decision) })       // 返回预设的 Allow / Deny
```

`seen` 让用例能断言“策略到底看没看到这次调用、看到的是什么”；`decision` 让同一个 fixture 可以切换裁决。

### 2.7 挂工具本体

```rust
let tool_owner = context.plugin(ShellForegroundPlugin, ShellForegroundConfig {
    kind,
    scope: authority.root_scope(),
    registration: registration(),               // source = "test/shell"
    required_capabilities: vec![capability],
    options,
    required_rewrite: rewrite,
    required_before,                            // 声明了就填 policy_id
}).await?;
```

到这里装配完成。`Fixture` 结构体把所有 owner 句柄都留着，供断言和 `close()` 使用。

### 2.8 三个调用辅助函数

| 函数 | 做什么 |
| --- | --- |
| `call(name, args)` | 构造 `ToolCall`，`call_id` 固定 `"call"` |
| `invoke(&f, call)` | `service.prepare()` 再 `service.invoke()`，一步走完 Runtime |
| `result(&invocation)` | 从 `Ok(Completed(result))` 取出 `ToolResult`，否则 panic |

`call_context(&f)` 构造的 `CallContext` 带一个 5 秒后的 deadline 和独立的 `CancellationToken`。取消用例用 `call_context_with_token` 把 token 留在外面，以便进程启动后再取消。

## 3. 用例一：正常执行

`bash_runs_foreground_command_with_cwd_env_and_merged_output`

### 3.1 装配差异

`adjust` 往 `options.env` 里插入 `SHELL_PROBE=显式 'quoted'`。策略是 `Some(Allow)`，所以会安装 before 替身。

### 3.2 调用

```rust
f.service.prepare(call("Bash", json!({
    "command": "printf 'out:'; printf '%s' \"$SHELL_PROBE\"; printf ':err' >&2; printf ':%s' \"${PWD##*/}\"; exit 7",
    "description": "probe"
})), call_context(&f)).await
```

`prepare` 阶段依次走 Resolve → Rewrite → Schema → ValidateInput → Mode → Before。Before 策略把收到的 `ToolPolicyInput` 推进 `seen` 并返回 Allow。`invoke` 阶段走 Guards → Execute。`ShellForegroundPlugin` 注册的 executor 调用 `foreground::execute()`，再调 `ShellExecutorService::execute()`，`LocalShellExecutor` 翻译成 `SubprocessSpec` 交给 `LocalSubprocessHost` 起进程。

### 3.3 断言逐条

| 断言 | 证明什么 |
| --- | --- |
| `output.is_error` | 退出码 7 被解释为错误结果 |
| `structured["exit_code"] == 7` | 真实退出码透传 |
| `structured["stderr"] == ""` | stderr 被合并进 stdout，不是单独一路 |
| `structured["stdout"] == "out:显式 'quoted':err:<tmpdir-name>"` | env 注入、cwd 设置、stderr 合并三件事同时成立 |
| `content.ends_with("Exit code 7")` | descriptor 在文本尾部追加退出码 |
| `seen[0].effective_arguments()["timeout"] == 120000` | rewriter 补的默认超时被冻结，策略看到的是冻结值 |
| `seen[0].call().arguments["description"] == "probe"` | 原始参数没有被改写破坏 |

`describe_output()` 里 `is_error` 的计算是：`!cancelled && (timed_out || !success || signal.is_some())`，而 `success = exit_code == 0 || no_matches || robocopy 特例`。退出码 7 不满足任何一个，所以 `is_error=true`。

## 4. 用例二：权限拒绝在进程之前

`bash_before_policy_deny_blocks_native_execution`

策略是 `Some(Deny { reason: "blocked" })`，命令是 `printf leaked > leaked.txt`。

Before 阶段策略返回 Deny，Runtime 直接构造 `ToolOutcome::Denied`，不会进入 Execute。断言两条：

```rust
assert!(matches!(invocation.outcome(), Ok(ToolOutcome::Denied { .. })));
assert!(!f.root.path().join("leaked.txt").exists());
```

第二条是核心：如果实现错误地先起进程再丢弃结果，文件就会存在。这个用例把“门禁在前”从设计约定变成了可执行的证明。

## 5. 用例三：必需策略缺失时 fail-closed

`bash_without_before_policy_rejects_required_producer`

`Fixture::missing_policy_for()` 调用 `assemble(kind, |_, _| {}, None, true)`：`declare_policy=true` 但 `policy=None`。结果是工具配置里写了 `required_before: vec![policy_id]`，而 Runtime 上根本没有这个策略。

调用后断言 `Err(ToolRuntimeError::Unavailable)`。这防的是装配事故：组合根漏装策略时，系统必须拒绝调用，而不是默认放行。

## 6. 用例四：输入校验先于策略

`bash_invalid_input_is_rejected_before_policy`

命令是空字符串。`foreground::parse()` 里 `command.is_empty()` 直接返回 `InvalidInput`。这发生在 Rewrite 阶段，早于 Before。

两条断言：

```rust
assert!(matches!(invocation.outcome(), Err(ToolRuntimeError::InvalidInput { .. })));
assert!(f.seen.lock().unwrap().is_empty());
```

第二条证明 before 策略一次都没被调用。意义是策略只应看到合法输入，垃圾请求不应该消耗权限判断。

## 7. 用例五：超时有界

`bash_timeout_is_bounded_and_reports_timed_out`

命令 `printf ready > started; while :; do :; done`，`timeout: 300`。

`foreground::execute()` 里有一个四分支的 `tokio::select!`，按 `biased` 顺序：

1. 进程自然结束
2. 代次取消
3. 调用截止时间到
4. 调用方取消

本用例命中的是 `shell.rs` 里 `LocalShellExecutor::run()` 内部的 select：进程等待、调用方取消、`expired(deadline)`。超时分支先 `stop.cancel()` 杀进程，再 `waiting.await` 等它真的退出，然后标记 `timed_out=true`。

外层断言 5 秒内返回，证明进程确实被杀；内层断言 `Completed` 且 `structured["timed_out"] == true`，证明超时不是错误，而是一个带标记的正常结果。`describe_output()` 会在文本尾部追加 `Command timed out.`。

## 8. 取消用例

### 8.1 调用方主动取消

`caller_cancellation_terminates_the_process_and_returns_cancelled`

```rust
let token = CancellationToken::new();
let context = call_context_with_token(&f, token.clone());
let execution = tokio::spawn(async move { service.invoke(prepared).await.unwrap() });
wait_for_start(&f).await;     // 轮询直到 started 文件出现，最多 20 秒
token.cancel();
```

`waiting_script` 是“写标记后死循环”，保证取消的是一个活着的进程，而不是已经跑完的。断言三条：

- 结果是 `Err(Cancelled)`
- 从开始到返回小于 12 秒，没有等自然结束
- `f.native.snapshot().occupied == 0`，进程槽位归还

### 8.2 丢弃等待 future

`dropping_the_caller_wait_cancels_and_releases_the_native_owner`

不主动取消，直接 `execution.abort()`。断言 task 以 cancelled 结束，然后在 15 秒内轮询到 `occupied == 0`。这防的是“调用方消失，进程变孤儿”。

## 9. 输出截断用例

`output_tail_is_bounded_even_when_lossy_utf8_expands_bytes`

脚本输出 `123456789-中文`，共 15 字节（9 个 ASCII + 两个三字节汉字）。`output_limit_bytes` 设成 7，正好切在“中”字中间。

`decode_tail()` 从尾部按字符边界回退，保证结果是合法 UTF-8。断言 `stdout.len() <= 7` 且 `stdout.ends_with("中文")`，同时 `truncated == true`。注意 `len()` 是字节数，`"中文"` 占 6 字节，加上前面的 `-` 正好 7。

第二个用例把上限设成 1，连一个汉字都放不下，断言尾部为空字符串而不是乱码。

## 10. PowerShell 用例

四个 Windows 专属用例和 Bash 的结构一一对应：正常执行（`Write-Output 'out:'; [Console]::Error.Write('err'); exit 3`）、可信 cwd、before 拒绝、必需策略缺失。

跨平台用例 `powershell_without_pwsh_is_unavailable_and_with_pwsh_it_runs` 验证一个 Bash 没有的行为：没有 pwsh 时，工具不报错，而是返回一个 `status: "preflight_unavailable"`、`executed: false` 的正常结果，`content` 是 `PowerShell execution is currently unavailable; no command was started.`。`describe_output()` 会严格校验这种结果的其他字段必须全为空，防止伪造。

## 11. 退出码解释不能跨解释器借用

`unit/foreground.rs` 里的 `powershell_raw_products_cannot_borrow_bash_native_exit_interpretation` 是纯单元测试，不起进程。它构造一个 `command_name: "grep"`、`exit_code: 1` 的 raw 输出，分别喂给 Bash 和 PowerShell 的 `describe_output()`：

- Bash：`grep` 没匹配到返回 1，被解释为“无匹配”而不是错误。
- PowerShell：同样的 raw 必须是错误，因为这个特例只属于 Bash。

`command_name()` 的提取很保守：脚本里出现任何 `;&|<>()[*?]{}~$\`#` 或控制字符就直接放弃，只用 `shlex` 切出第一个词，且开头不能是 `VAR=...`。这是展示层的解释，不参与授权。

## 12. plugin.rs 与 contract.rs

`plugin.rs` 验证 `ShellExecutorPlugin` 发布的服务名是 `codeagent.shell.executor`，并且 `dispose()` 之后调用工具会失败。它不走标准的 `close()`，而是手动按 tool → subprocess → runtime 的顺序 dispose。

`contract.rs` 定义一个 `Foreign` 插件，用 `Factory::activate()` 挂载，断言返回 `InvalidInput`。这验证每个 L2 的 Factory 只接受自己 crate 的组件，防止跨插件装配。

## 13. 收尾：`close()`

除了 `plugin.rs`，每个用例结尾都是：

```rust
close(f).await;
```

它按 tool → shell → subprocess → runtime 的逆序 dispose，每一步都断言 `cleanup_failures.is_empty()`。所以这组测试同时也在验证卸载顺序：先撤工具注册，再停 Shell 服务，再停进程底座，最后停 Runtime。

## 14. 这组测试没有覆盖什么

| 缺口 | 说明 |
| --- | --- |
| 生产装配 | 七步装配由 fixture 完成，`bootstrap` 里没有对应代码 |
| 真实权限插件 | before 策略是测试替身，`permission` 插件的规则判断在它自己的测试里 |
| agent-runtime 调用 | 测试直接调 `service.invoke()`，没有经过模型 → tool_call → 会话写回 |
| 审批链路 | before 返回 Ask 后由 `permission-approval` 接手，这个组合未在本 crate 验证 |
| Linux 行为 | `cfg(not(windows))` 的路径靠 CI |

这五项都属于后续的装配和系统级集成工作，不在工具 crate 的职责内。
