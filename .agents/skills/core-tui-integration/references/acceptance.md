# 从交付包验证 Core 与外部 TUI

## 启动方式决定可以验证什么

| 方式 | 操作 | 可验证的结果 |
|---|---|---|
| Core 单独运行 | 从包内运行 `codeagent -p '只回复 1+1 的结果'` | 进程退出成功且输出正确答案，可以继续检查 SDK/TUI |
| 默认共享交互 | 设置独立的绝对 `CODEAGENT3_CONFIG_DIR`，从包内启动两个 `codeagent` 窗口 | 两个 TUI 连接同一独立 Core；窗口全部退出后监听仍可认证访问；测试结束后显式停止测试宿主。 |
| standalone | 使用另一独立数据目录执行 `codeagent --standalone` | 当前 Core 进程提供监听，TUI 退出后本次 Core 和监听均消失。 |
| 两个 TUI 连接常驻 Core | 启动一个 Core，两个独立 TUI 先后用 `--server-url` 和同一会话 ID 连接 | 客户端退出后，服务端仍在等待的问题可以由新客户端加载、回答 |

使用含有效模型配置的测试环境；需要临时配置时，将其权限限为当前用户可读，只复制模型请求所需设置。预先创建空的 `TEST_WORKSPACE`，使用绝对路径。Core 会话、临时配置与真实项目数据分开存放。证据只取会话和请求 ID、状态、文件摘要以及无凭据的终端画面。

### 常驻 Core 的可复现启动方法

在同一个交互式终端中运行。先设置 `BIN` 为交付包的 `bin` 绝对路径，并设置 `TEST_WORKSPACE`。SDK 的 `serve` 启动握手包含临时凭据，关闭 shell 跟踪，把握手保存在私有临时目录，避免将原文复制到验收记录。

```sh
set +x
RUN=$(mktemp -d)
(cd "$TEST_WORKSPACE" && exec "$BIN/codeagent" serve \
    --config-dir "$RUN/data" --port 0) >"$RUN/ready" 2>"$RUN/core.log" &
CORE_PID=$!
```

等到握手文件首行完整，再读取地址和临时令牌；若进程已经退出，检查 `core.log` 并停止本次验证。

```sh
CORE_URL=$(python3 -c 'import json,sys; print(json.loads(open(sys.argv[1]).readline())["base_url"])' "$RUN/ready")
CODEAGENT_AUTH_TOKEN=$(python3 -c 'import json,sys; print(json.loads(open(sys.argv[1]).readline())["auth"]["token"])' "$RUN/ready")
export CODEAGENT_AUTH_TOKEN
(cd "$TEST_WORKSPACE" && env -u CODEAGENT_TUI_EXECUTABLE \
  "$BIN/codeagent" --server-url "$CORE_URL" --server-dir "$TEST_WORKSPACE")
```

可先在 TUI 仓单独运行自带的真实 SDK 冒烟，用同一组服务地址、凭据和工作目录验证客户端所链接的 SDK。这个用例会创建自己的会话。

```sh
(cd "$TUI" && CODEAGENT_SERVER_URL="$CORE_URL" CODEAGENT_SERVER_WORKSPACE="$TEST_WORKSPACE" \
  cargo test --locked -p codeagent-tui --lib remote_sdk_prompt_renders_a_real_assistant_in_the_tui -- --ignored --nocapture)
```

第一个客户端退出后，确认 `kill -0 "$CORE_PID"` 成功，再启动新的 TUI。将 `SID` 设为第一轮记录的会话 ID。

```sh
(cd "$TEST_WORKSPACE" && env -u CODEAGENT_TUI_EXECUTABLE \
  "$BIN/codeagent" --server-url "$CORE_URL" --server-dir "$TEST_WORKSPACE" --sessions "$SID")
```

验证完成后关闭客户端，终止本次手动启动的 Core 并等待它退出，取消 `CODEAGENT_AUTH_TOKEN` 环境变量；复制已脱敏的验收证据，再删除本次 `mktemp` 创建的临时目录。默认 resident 宿主需显式停止，只有 standalone 私有 Core 随客户端退出。重启 Core 后，失去工具等待者的旧问题按生命周期结束。

## 按需求选验收场景

| 场景 | 操作与通过条件 |
|---|---|
| 两轮对话 | 第一轮给出一个唯一的测试代号，第二轮要求复述。记录同一会话 ID、两轮实际回答和完成状态。检查终端捕获中无 Core 结构化模型日志，同时在 SDK 配置的 Core 日志文件中找到对应时间的请求结果。带文件日志修复的 alpha 版本使用配置目录下的 `logs/core-stderr.log`。 |
| 模式切换与 Write | 默认规则、同一会话，每轮要求用 `Write` 写一个新文件和不同内容。Default 弹窗前确认文件不存在，选“仅本次允许”后核对内容。按 Shift+Tab 到 Accept Edits（页脚 `Edit`），不发送审批按键，核对第二个文件已写入。继续按 Shift+Tab 回 Default，第三个文件应恢复审批。记录实际经过的模式；若出现 Bypass 确认，只在独立测试会话按需暂时经过，期间不发任务。 |
| 大参数与长任务 | 要求生成单文件 HTML；记录实际 `Write` 内容或序列化参数的字节数，并注明测量口径。要验证旧的 4 KiB 阈值，选取超过 4096 字节且小于当前上限的**单次**调用。要验证会话租约，用真实运行时间超过当前回收周期的同一轮，记录起止时间、工具结果和完成状态，再观察空闲后发生的回收。可运行页面再检查页面行为。 |
| 待处理问题恢复 | 在支持该路由的常驻 Core 上让模型真实调用 `AskUserQuestion`，记录会话 ID、问题请求 ID 和选项。若工具执行本身需要审批，先允许调用。出现问题后先不作答，断开第一个客户端并保持 Core 存活。用新 TUI 恢复同一会话，核对 `GET /api/v2/question` 返回 200 且含同一 ID，界面显示原选项。选一项，核对 reply 成功、原工具继续执行；再恢复一次，确认已回答 ID 从列表消失。 |
| 进程与部署视图 | 用 `ps -o pid,ppid,comm -p <PID>` 和 `lsof -nP -a -p <Core-PID> -iTCP -sTCP:LISTEN` 对照包内实际执行路径、Core PID、监听端口与退出行为。区分私有启动和连接已有服务。记录 CLI 到 TUI 的实际启动行为及 Core 内挂载的插件。 |
| 凭据与其他客户端 | 使用配套 SDK transport，确认设备令牌刷新后继续调用；Core 实例改变时明确重连。TUI 退出后另一个 SDK/HTTP 消费端仍能访问。`/web` 连接同一 Core 并使用浏览器凭据；ACP、Desktop、Mobile 的界面和协议适配分别验收，不把 SDK 夹具当成这些客户端已经交付。 |

自动化需要真正的伪终端，可使用独立 tmux socket，`send-keys BTab` 对应 Shift+Tab，`capture-pane -p` 留存可见界面。通过条件同时核对界面、后端结果和副作用。模型只回复“已完成”但缺少工具调用时，记录这次遗漏，重新取得一次真实工具调用再下结论。

## 遇到阻断时

- Core 单独调用失败时，先区分模型配置缺失、提供方拒绝与执行器报错；SDK/TUI 的失败单独归因。
- SDK 返回 404 时，记录 HTTP 方法、版本前缀和目标操作。对照 `core-openapi`、实际宿主路由和插件挂载；契约中存在的接口也可能尚未接线。
- HTTP 200 且 TUI 无卡片时，核对列表是否真含目标请求、主体/工作目录/会话 ID 是否匹配、DTO 是否成功解码，以及工具是否仍在等待。恢复列表与实时 SSE 分别留证。
- 模式切换有回包而审批行为不变时，对照返回的实际 `permissionMode` 以及运行 `Write` 时使用的主体、工作区和会话。出现终端刷日志时核对私有 Core 的 stderr 去向和 TUI 实际链接的 SDK。
