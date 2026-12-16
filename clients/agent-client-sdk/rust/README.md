# Rust SDK Runtime

`create_code_agent_client` 创建 Fields 客户端。HTTP 错误默认通过 `FieldsResponse.error` 返回，同时保留请求和原始响应。设置 `ClientOptions.throw_on_error = true` 可将 HTTP 错误作为外层 `Err` 返回。Data 客户端始终将 HTTP 错误作为 `Err` 返回。

客户端工厂需要显式传入应用 ID 和 API Key。调用方可用 `sdk_app_id()` 和 `sdk_api_key()` 读取默认值。API Key 由运行时配置提供。

## 选择本机执行方式

新代码通过 `connect().await?` 连接默认共享宿主。需要指定目录时，使用 `connect_with(ConnectionMode::Shared(options))` 并传入 `ResidentOptions`。显式端点使用 `ConnectionMode::Attach(ClientOptions)`，失败后不会启动其他宿主。共享与直连模式的 `close().await?` 只释放客户端。新入口在独立模式下等待私有子进程退出，保留运行目录。旧 `ServerHandle::close` 仍在后台等待子进程退出。

例如，脚本用独立子进程执行，结束时等待该子进程退出。

```rust
use codeagent_sdk::{ConnectionMode, ServerOptions, connect_with};

let options = ServerOptions::new(std::env::current_dir()?, config_root);
let connection = connect_with(ConnectionMode::Standalone(options)).await?;
let health = connection.client.global_health().await?;
connection.close().await?;
```

上例的 `config_root` 是用户配置根路径。每次在其 `runs/sdk-*` 下创建独立目录。关闭子进程后保留数据。旧版显式启动 API 继续按调用者提供的配置目录启动，已有应用可以按需迁移。

## 兼容启动入口

`create_code_agent_server` 启动服务并返回 `ServerHandle`。一次完成启动和客户端创建时，v2 使用 `create_code_agent`，v1 使用 `v1::create_code_agent`。同一个服务句柄可分别调用 `client()`、`client_v1()`、`data_client()` 和 `data_client_v1()`。

`ClientOptions.base_url` 接受服务根地址或对应版本的 API 前缀，例如 `http://127.0.0.1:8765` 或 `http://127.0.0.1:8765/api/v2`。地址中的查询、片段或凭据会触发配置错误。

## 按需连接常驻宿主

应用首次连接时，SDK 会在当前用户下启动独立的后台宿主。使用同一数据目录的应用共享该实例，所有客户端退出后服务继续运行。重启电脑后，下次连接会再次启动。无需预先运行安装命令。

```rust
use codeagent_sdk::connect_or_start_resident;

let client = connect_or_start_resident().await?;
let health = client.global_health().await?;
```

如果命令只需确保宿主就绪、输出连接信息后退出，可使用 `ensure_resident_connection()`。返回的 `expires_at` 为 Unix 秒；这份凭据是快照，到期后可再次调用获取当前凭据。`Debug` 隐去令牌，命令通过 `expose_token()` 显式输出。

```rust
let connection = codeagent_sdk::ensure_resident_connection().await?;
println!("{}", serde_json::json!({
    "url": connection.url(),
    "token": connection.expose_token(),
    "expires_at": connection.expires_at(),
}));
```

部署时将支持常驻协议的 `codeagent`（Windows 为 `codeagent.exe`）放在应用可执行文件旁边。SDK 也识别旧版 `codeagent-core` 和运行时包 `codeagentcli`，并支持已配置的 `CODEAGENT_BINARY_PATH` 或 SDK 运行时目录。默认服务数据目录按当前用户选择：

- macOS：`~/Library/Application Support/codeagent/resident`
- Linux：`$XDG_DATA_HOME/codeagent/resident`，未设置时使用 `~/.local/share/codeagent/resident`
- Windows：`%LOCALAPPDATA%\codeagent\resident`

多个项目默认共享服务。`codeagent` 产品入口采用同一规则。显式 `ResidentOptions.data_dir` 优先于绝对路径 `CODEAGENT3_CONFIG_DIR`，未设置时使用上述平台目录；相对覆盖路径会被拒绝。项目工作目录通过 `ResidentOptions.directory` 传递，不改变宿主身份。需要隔离数据或自定义宿主时，从 `ResidentOptions::default()` 开始只设置需要覆盖的字段。Unix 下已有的按需数据目录须属于当前用户，权限为 `0700`。Windows 下首次拉起需要调用进程所在的 Job 允许创建独立子进程。

TUI、Desktop、ACP 适配器等需要选择 Data/Fetch 工厂或添加转换器时，使用 `resident_client_options` 获取带自动续签的 transport，再构造所需客户端。关闭客户端不会停止宿主。浏览器经一次性连接码获得浏览器凭据；Mobile 使用网关或显式远程接入，不读取本机发现文件。

```rust
let mut options = codeagent_sdk::resident_client_options(Default::default()).await?;
options.directory = Some(codeagent_sdk::Directory::Fixed(workspace));
let client = codeagent_sdk::v2::create_code_agent_client_data(options).await?;
```

应用退出时释放客户端即可。手动停止按需宿主使用 `codeagent resident-stop --data-dir <绝对路径>`。手动停止后，自动连接会被拒绝。先对同一目录执行 `codeagent start --data-dir <绝对路径>` 解除停机意图，再重新连接。已通过 `service-install` 注册的目录继续由系统服务管理器启动和停止，保留其部署配置。宿主重启后再次调用 `connect_or_start_resident` 获取新客户端。

Windows 进程级回归需在允许 breakaway 的终端执行编译后的测试程序，避免 Cargo 测试 Job 的限制，见[原生宿主验收](../../../docs/local-development.md#windows-共享宿主测试)。

SDK 通过本机回环 HTTP 发送短期设备读写令牌。宿主加密保存发现记录，SDK 在令牌到期前按需刷新。普通业务客户端没有停机权限。

## 从源码构建与打包

首次检出或契约变更后，在仓库根目录依次运行 `python3 -B scripts/export_openapi.py` 和 `python3 -B scripts/generate_rust_sdk.py --from-source`。从干净检出执行这两步后，用 `cargo package --locked --allow-dirty -p codeagent-sdk` 打包。Cargo 会将未入库的生成源码纳入包中并验证编译。

离线生成时，传入 `v1.json v2.json` 生成 public SDK，追加 `--internal internal.json` 可同时生成 internal 类型。两种快照模式只需要 Python 和 rustfmt。

v2 internal 接口的类型可从 `codeagent_sdk::types::internal::{requests, responses, events}` 按领域导入。
公共版手工调用内部接口时用 `FetchClient` 指定方法和路径，用 `serde_json::to_value` 序列化 query、body，再将响应或 SSE 帧反序列化为对应类型。公共版的 v1/v2 客户端方法只覆盖 public 接口。

需要同时构建两种发行包时，在仓库根目录运行：

```sh
python3 -B scripts/export_openapi.py
python3 -B scripts/package_rust_sdks.py
```

两个经过 Cargo 验证的 `.crate` 位于 `tmp/ci/rust-sdk/`。公共包沿用 `codeagent-sdk`；内部全量包 `codeagent-sdk-full` 在同一个 v2 客户端上额外提供内部方法，例如 `client.team_list().await`。两者的 v1 接口相同。将全量包发布到内部 Cargo registry 后，消费方可在依赖中指定包名，现有 `use codeagent_sdk::...` 路径保持可用：

```toml
[dependencies]
codeagent-sdk = { package = "codeagent-sdk-full", version = "0.1.0", registry = "internal" }
```

`internal` 为示例 registry 名称。离线生成全量绑定时使用 `python3 -B scripts/generate_rust_sdk.py v1.json v2.json --internal internal.json --edition full --output tmp/sdk-full/gen`。

## 拦截器与请求级选项

`ClientOptions.interceptors` / `client.interceptors()` 提供 TS `createInterceptors` 等价的三个钩子，每列独立 id，支持 `use`/`eject`/`exists`/`update`/`clear`：

```rust
options.interceptors.request.r#use(Arc::new(|mut request| {
    request.headers_mut().insert("x-trace-id", HeaderValue::from_static("t-1"));
    Ok(request)
}));
```

- request 拦截器在客户端默认头之后、发送之前运行，可改写 URL 与 header；
- response 拦截器在响应头到达时接收状态、响应头及尚未消费的 body；raw 和 SSE 均保持流式读取；
- error 拦截器在错误进入 `FieldsResponse.error` 信封或抛出之前运行，可读取可选的响应/请求上下文。

非 SSE 操作保留原签名，另有同名加 `_with_options` 后缀的方法，尾部接受 `options: Option<&RequestOptions>` 做逐请求覆盖：`headers`
（同名覆盖客户端默认）、`cancellation`（`CancellationToken`，中断发送与收流并返回
`SdkError::Cancelled`）、`throw_on_error`（优先级高于 `ClientOptions.throw_on_error`）。
`ClientOptions` 另提供客户端级 `request_validator` / `response_validator` /
`response_transformer` 钩子。后两者作用于生成操作的成功 JSON 响应（含 admission），先校验解析后的 JSON，再转换并反序列化为返回类型。

`FetchClient` 暴露 `get/post/put/patch/delete/head/options/connect/trace` 全部动词、
按方法的 SSE 订阅（`sse_get`/`sse_post`/...）、`request(method, path, query, body, options)`
以及只读的 `base_url()` 与纯拼接的 `build_url(path, query)`（不注入 directory、不发请求）。

普通 HTTP 请求的 `ClientOptions.timeout` 默认为 `None`。调用方可以设置
`options.timeout = Some(std::time::Duration::from_secs(300))`，也可以通过
`RequestOptions.timeout` 单次覆盖。使用 SDK 启动宿主时，`ServerOptions.request_timeout`
将默认值传给该句柄创建的客户端。等待响应头和读取正文共用同一个截止时间，
到期返回 `SdkError::Timeout`，主动取消返回 `SdkError::Cancelled`。裸响应已交付后，
读取正文时发生的超时或取消可从帧错误中 downcast 为 `SdkError`。SSE 订阅由
`SseOptions` 控制，可以持续超过普通 HTTP 的时限。

裸请求需要将非 2xx 作为错误处理时，使用
`FetchClient::request_checked(method, path, query, body, options)`。
成功响应仍可流式读取。非 2xx 最多读取 8 KiB 诊断正文，能解析共享错误信封时返回
`SdkError::Api`，其他情况返回带状态和正文预览的 `SdkError::HttpResponse`。
原有 `request` 和动词方法继续返回原始 HTTP 状态。网络面板可以在 request 拦截器中
将本地请求 ID 写入 `request.extensions_mut()`，在 response/error 拦截器中读取同一个
ID、方法和 URL。response 回调表示响应头已到达，之后的正文错误仍会触发 error 回调。

## Windows .bat 启动口径

`std` 会用 `cmd.exe /c` 包裹 `.bat` 启动器。SDK 尝试将包装进程绑定到 Job Object。成功时 Warn 说明跟踪对象为 cmd.exe；失败时 Warn 说明包装进程未绑定。

## base_url 格式

`ClientOptions.base_url` 接受 HTTP 和 HTTPS。CodeAgentCLI 的 ready 消息给出
`http://host:port`，客户端会追加所选版本的 `/api/v1` 或 `/api/v2`。
已经带有同版本前缀的地址会直接使用，例如 v2 客户端接受 `http://host:port/api/v2/`。

带查询串（`?x=1`）、fragment（`#x`）、用户凭据（`http://user:pass@host`）
或错配版本（例如 v2 客户端收到 `/api/v1`）的地址会返回 `SdkError::InvalidInput`。

## SSE 状态恢复

SSE 不再提供状态快照接口。有效的已应用 cursor 用于普通断线回放；首次加载、日志身份更换或历史过期时，由客户端建立新的 workspace 订阅，再通过业务只读接口读取当前关注状态。读取期间变化标记对应资源并合并重读，成功后才确认游标，不能以具有执行副作用的 resume 替代读取。

恢复编排使用 `sse_frames` 和 `SseProgress` 的显式确认，避免顺序消费接口在业务重读之前确认帧。不要把历史 delta 重复追加到新读到的状态。`server.connected` 和 `server.checkpoint` 只给日志位置，不保证业务状态完整。该方案采用最终对齐；准确接续增量需要业务版本，见 [SSE 设计](../../../docs/sse-event-bus.md)。

## V2 主动选模

用户确认切模时，用 `session_update` 单独提交 `model` 对象，包含 `providerID` 和 `id`，无需额外查询参数。Core 保存会话选择后，对有权限的持久会话同步个人偏好、用户配置和项目本地配置。`session.model_sync()` 返回可选的同步结果。`preference`、`user`、`project` 为 `false` 表示对应目标未同步，已保存的会话选择仍然生效。

`SessionUpdateRequestV2.model` 传 `None` 保留原选择，传 `Some(Some(target))` 切换并同步偏好，传 `Some(None)` 仅让当前会话恢复默认。`session_create` 提供的模型只用于初始化会话。若用户在欢迎页主动选模，创建成功后再对返回的会话 ID 提交一次选模 PATCH，即使模型相同也会同步偏好。
