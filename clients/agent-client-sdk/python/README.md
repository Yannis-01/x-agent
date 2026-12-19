# CodeAgent Python SDK

CI 导出公共 OpenAPI 后运行 `bash .ci/build-python-sdk.sh`，将生成的 v1/v2 接口和模型打进 `clients/agent-client-sdk/python/dist/` 下的 wheel。本地可用 Python 3.10+ 和 pip 运行同一脚本。

如需同时生成源码包和 wheel，运行 `python -m build clients/agent-client-sdk/python`。构建从公共 OpenAPI 快照生成 v1/v2 的同步与异步接口和模型。仓内首次构建缺少快照时会调用 Rust 导出器，需要其锁定的依赖。发行的 sdist 已含生成层，可直接构建 wheel。

```python
from codeagent_sdk import create_code_agent_server
from codeagent_sdk.v2.api.global_ import global_health

server = create_code_agent_server(cwd=".", config_dir=".codeagent",
                                  app_id="my.app", api_key="...")
try:
    with server.client("v2") as client:
        health = global_health.sync(client=client)
        print(health.healthy)
finally:
    server.close()
```

根入口是 v1；从 `codeagent_sdk.v2` 导入 `create_client` 可以连接已有服务。`create_client`、`server.client()` 和 `create_code_agent()` 允许省略 `app_id` 和 `api_key`。缺失的凭据按空字符串提交，`app_id` 为空时 SDK 不自动添加 `x-app-id` 请求头。即使两者都为空，客户端仍会请求认证准入接口，由服务端决定是否放行。

服务须在相应版本的 `POST /api/v{1,2}/auth/validate` 返回成功状态和 `{"success": true}`。凭据被拒绝或路由缺失（HTTP 404）时，客户端创建失败。准入请求默认使用 5 秒的 HTTPX 各阶段超时。直接调用 `create_client` 时，显式设置的客户端 `timeout` 也适用于准入请求。要单独覆盖准入超时，可向 `create_client`、`server.client()` 或 `create_code_agent()` 传入 `admission_timeout=10.0`。启动入口的 `timeout` 仍控制等待 Core 就绪的时间。

二进制优先使用显式 `binary_path` 或 `CODEAGENT_BINARY_PATH`。Windows x64、Linux x64 和 Linux arm64 从同版本的平台 wheel 加载 `codeagent_sdk/bin/codeagentcli[.exe]`；发布主包前需先在同一索引提供对应平台 wheel。macOS 可指定原生 `codeagent` 的绝对路径。

运行 `python -m unittest discover -s tests` 验证已安装的 SDK。设置 `CODEAGENT_BINARY_PATH` 后会额外通过真实 Core 验证启动、HTTP、事件和退出。

读取 SSE 可用 `from codeagent_sdk.v2.api.event import event_subscribe`，再迭代 `event_subscribe.stream(client=client, directory=...)`。完整事件块的结束空行提交续传游标，仅含 `id:` 的完整块也会更新游标。每帧提供 `event`、`data`、`id`；异步使用 `async_stream`。提前停止时使用 `contextlib.closing` 或 `aclosing` 释放连接。流结束（包括 HTTP 204 空响应）、网络中断或收到 HTTP 408、429、500、502、503、504 时默认重连；其余非成功状态直接抛出 `httpx.HTTPStatusError`，退避从 3 秒到 30 秒，可通过 `max_retries=0` 禁止重连。

制作平台 wheel 时，使用该平台 Release 目录（包含 `codeagent` 或 `codeagent.exe`）。例如使用已安装 `wheel` 的 Python 3.11+ 运行 `python scripts/build_runtime.py linux-x64 /path/to/linux-x86_64 --out-dir dist`，有企业证书时追加 `--cert /path/to/cert.pem`。安装验收可将此 wheel 与主包放在同一目录，在目标机器的空虚拟环境执行 `pip install --find-links dist codeagent3==0.1.0`。

## 连接共享宿主

新入口 `codeagent_sdk.connect(app_id=...)` 默认用本机启动器授予的凭据握手并返回 v2 客户端。显式提供 `api_key` 时同时要求应用准入成功。`config_dir` 指定共享数据根目录，项目路径传给 `directory`。通过 `connection.client` 调用业务接口，同步调用结束后使用 `connection.close()`，异步调用结束后使用 `await connection.aclose()`。

传入 `mode="attach"`、`base_url`、`token` 和 `api_key` 时只连接指定端点。`mode="standalone"` 在 `runs/sdk-*` 中启动私有进程，关闭连接会停止该进程并保留数据。旧入口 `create_code_agent` 与 `create_code_agent_server` 仍显式启动子进程。共享宿主换代后须重新连接，不能自动重交未确认的输入。

## SSE 状态恢复

生成的 v1/v2 SDK 不再包含状态快照入口和模型。普通断线使用有效游标续读；首次加载或历史失效时，应用先建立 workspace 订阅，再读取业务当前状态，读取期间变化合并重读。HTTP 409 及 `server.stream_reset` 交由应用处理，不能无条件重试旧游标，也不能调用会启动执行的 resume 来刷新状态。Python 流的网络游标不代表业务状态已应用；跨进程恢复时，应用自行保存已经处理的位置与状态。外部客户端恢复编排需要单独接入和验收。
