# CodeAgent TypeScript SDK

运行时支持 Node.js 18 及以上和 Bun。构建和运行仓内测试使用 Node.js 22 及以上。根入口提供 v1，v2 从 `@codeagent3/sdk/v2` 导入。运行时使用 Node 原生 fetch。构建会读取 Core 仓库的两份公共 OpenAPI 快照，生成资源方法和 TypeScript 类型。

从干净检出构建时，先在仓库根目录导出契约快照。这一步需要 Cargo 能读取锁定的 Git 依赖。如果已有同一版本的 `contracts/openapi/openapi-v1.json` 和 `openapi-v2.json`，可以直接从第二条命令开始。

```sh
python3 -B scripts/export_openapi.py
cd clients/agent-client-sdk/typescript
npm ci
npm run build
```

已有服务可直接传入地址、令牌和应用凭据创建客户端。需要 SDK 启动私有 Core 时，将 `CODEAGENT_BINARY_PATH` 指向本机可执行文件，并提供已有的工作目录和配置目录。

```ts
import { createCodeAgentServer } from "@codeagent3/sdk/v2";

const server = await createCodeAgentServer({
  cwd: process.cwd(),
  configDir: process.env.CODEAGENT3_CONFIG_DIR!,
});
try {
  const client = await server.client({ appId: process.env.SDK_APP_ID!, apiKey: process.env.SDK_API_KEY! });
  const health = await client.global.health();
  console.log(health.healthy);
} finally {
  await server.close();
}
```

`createCodeAgentClient` 返回解码后的数据，HTTP 错误会抛出。`createCodeAgentDataClient` 在 HTTP 错误时返回 undefined。`createCodeAgentFetchClient` 提供带状态码的原始响应、拦截器和 SSE。配置目录包含用户级服务数据，应用凭据可通过 `server.client({ appId, apiKey })` 显式传入。

运行 `npm test` 验证客户端行为。设置 `CODEAGENT_BINARY_PATH` 后，同一条命令还会启动真实 Core，分别调用 v1、v2 健康接口，读取 v2 事件流首帧并验证子进程退出。

读取原生 Core 的 SSE 时，可通过订阅选项的 `onSseEvent(frame)` 读取事件名。连接首帧的 `frame.event` 为 `server.connected`，`frame.data` 含 `epoch`。

资源客户端支持逐请求传入 `responseStyle: "fields"`，裸客户端支持 `responseStyle: "data"`。SSE 迭代器按顺序返回每个带 `data:` 的帧。JSON 会被解析，普通文本保留为字符串。资源订阅的迭代值类型为 `unknown`，因为同一条流也能收到连接帧、未知事件和文本。调用方可以用类型守卫识别所需的业务事件，再访问其字段。

若自定义工厂在启动时就已确定，使用 `const server = await CodeAgentLauncher.start(options, factory)`，此时 `server.client()` 和重启后的句柄均保留工厂返回类型。默认启动句柄的 `setClientFactory(factory)` 要求工厂返回该版本的 SDK 客户端。

TypeScript 无法追踪通过其他引用替换工厂后的结果类型。如果需要静态检查启动后换成另一种客户端的代码，使用 `CodeAgentLauncher.start<MyClient>(options)` 后再调用 `setClientFactory(factory)`。此时 `client()` 的类型包含默认客户端和 `MyClient`，可按业务字段收窄。

非抛错模式下遇到断网或取消时，错误信封的 `response` 为 `undefined`，请用 `result.response?.status` 读取状态。创建裸客户端时设置的 `responseStyle`、`throwOnError` 和 `parseAs` 会体现在请求返回类型上。`setConfig` 可以更新这些策略，允许的值由客户端的类型决定。例如，需要在两种响应形态之间切换时，用 `createCodeAgentFetchClient<"fields" | "data">(options)` 声明这两种可能值。此时不指定响应形态的调用需处理两种结果；逐请求显式传入 `responseStyle` 可得到对应的返回类型。

项目事件订阅可显式传入 `client.event.subscribe({ directory })`。预启动仅比较 `cwd`、`configDir`、`binaryPath`、`binaryArgs`、`skipSafeCheck`、`settingsPath`、`appId` 和 `env.SDK_APP_ID`；命中时沿用已启动进程的环境及监听端口。

服务句柄也可用相同凭据创建裸客户端（`server.fetchClient()`）。v2 支持通过 `directory: () => currentProject` 在请求时选择目录。事件流在服务端关闭连接后会自动重连，调用方可用 AbortSignal 取消订阅。启动诊断保留 stderr 最后 4000 个字符；需要展示内核启动进度时传入 `onKernelNotification`。默认将启动期带内核标记的行去标记后写到 fd 2，ready 后将子进程 stderr 转发到 `process.stderr`。终端应用可设置 `forwardStderr: false` 关闭转发。

`server.restart()` 成功后，原服务句柄也指向新进程。已创建的 HTTP 客户端仍使用旧地址与 token，可用 `await server.client()` 重新创建。每次 RESTART 事件保存该次启动的地址、token 和 PID，事件上的客户端方法始终使用这组连接信息。后续再次重启后，旧事件的 `close()` 会直接完成，`restart()` 返回 `null`。

如果在重启握手期间调用原句柄的 `close()`，SDK 会取消正在启动的子进程，并等待它退出。

`server.onStateChange(callback)` 订阅健康探测的状态变化，返回注销函数。正常探测间隔为 30 秒。收到 4xx 或 5xx 时累计连续失败并进入 `ACCELERATE`；首次失败后等待 60 秒再探测，之后连续失败时等待 90 秒。收到 2xx 或 3xx 时清零并恢复 30 秒间隔。每次探测的状态、耗时（`durationMs`）、连续失败次数和错误类别也通过 `onLog` 的可选第三个参数提供。

所有客户端工厂都会先调用对应版本的 `POST /auth/validate` 一次，最多等待 10 秒。与 Rust SDK 一致，凭据为空或服务端在成功响应中明确拒绝时，创建客户端失败；缺少路由（404）、网络故障、超时或响应格式不符时继续创建。显式调用该接口仍按普通业务请求返回结果。

Windows 下优先使用当前用户的 DPAPI 加密，失败后尝试文件加密。如果两者均失败，兼容逻辑会返回输入原文；调用方不能把这个返回值直接当作加密成功的凭据保存。Windows 上对非空 ID 调用 `clean()` 会直接完成。

`close()` 先尝试 HTTP shutdown（最多 2 秒），收到成功响应时再给 Core 最多 5 秒自行退出。随后对仍在运行的子进程调用 `kill()` 并等待退出。在 Unix 上这会发送 `SIGTERM`；若自定义宿主一直忽略它，关闭也会一直等待。

## 连接共享宿主

从 `@codeagent3/sdk` 导入 `connect`。`await connect()` 默认连接共享宿主并返回 v2 客户端与 `close()`。`configDir` 是共享数据根目录，项目路径用 `directory` 指定。设置 `mode: "attach"`、`baseUrl` 和 `authToken` 时只连接指定端点。

例如，读取健康状态后释放当前连接，其他客户端仍可继续使用宿主。

```ts
import { connect } from "@codeagent3/sdk";

const session = await connect();
try {
  await session.client.global.health();
} finally {
  await session.close();
}
```

使用 `mode: "standalone"` 会在 `runs/sdk-*` 启动私有进程。`close()` 只负责停止自己的进程，目录及内容保留。旧入口 `createCodeAgent` 和 `createCodeAgentServer` 保持子进程语义。共享宿主换代后须重新连接，不能自动重交未确认的输入。
