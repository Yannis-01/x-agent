# Rust SDK Runtime

`create_code_agent_client` 创建 Fields 客户端。HTTP 错误默认通过 `FieldsResponse.error` 返回，同时保留请求和原始响应。设置 `ClientOptions.throw_on_error = true` 可将 HTTP 错误作为外层 `Err` 返回。Data 客户端始终将 HTTP 错误作为 `Err` 返回。

客户端工厂需要显式传入应用 ID 和 API Key。调用方可用 `sdk_app_id()` 和 `sdk_api_key()` 读取默认值。API Key 由运行时配置提供。

`create_code_agent_server` 启动服务并返回 `ServerHandle`。一次完成启动和客户端创建时，v2 使用 `create_code_agent`，v1 使用 `v1::create_code_agent`。同一个服务句柄可分别调用 `client()`、`client_v1()`、`data_client()` 和 `data_client_v1()`。

`ClientOptions.base_url` 接受服务根地址或对应版本的 API 前缀，例如 `http://127.0.0.1:8765` 或 `http://127.0.0.1:8765/api/v2`。地址中的查询、片段或凭据会触发配置错误。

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

## Windows .bat 启动口径

`std` 会用 `cmd.exe /c` 包裹 `.bat` 启动器。SDK 尝试将包装进程绑定到 Job Object。成功时 Warn 说明跟踪对象为 cmd.exe；失败时 Warn 说明包装进程未绑定。

## base_url 格式

`ClientOptions.base_url` 接受 HTTP 和 HTTPS。CodeAgentCLI 的 ready 消息给出
`http://host:port`，客户端会追加所选版本的 `/api/v1` 或 `/api/v2`。
已经带有同版本前缀的地址会直接使用，例如 v2 客户端接受 `http://host:port/api/v2/`。

带查询串（`?x=1`）、fragment（`#x`）、用户凭据（`http://user:pass@host`）
或错配版本（例如 v2 客户端收到 `/api/v1`）的地址会返回 `SdkError::InvalidInput`。
