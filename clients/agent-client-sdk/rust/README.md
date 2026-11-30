# Rust SDK Runtime

`create_code_agent_client` 创建 Fields 客户端。HTTP 错误默认通过 `FieldsResponse.error` 返回，同时保留请求和原始响应。设置 `ClientOptions.throw_on_error = true` 可将 HTTP 错误作为外层 `Err` 返回。Data 客户端始终将 HTTP 错误作为 `Err` 返回。

客户端工厂需要显式传入应用 ID 和 API Key。调用方可用 `sdk_app_id()` 和 `sdk_api_key()` 读取默认值。API Key 由运行时配置提供。

`create_code_agent_server` 启动服务并返回 `ServerHandle`。一次完成启动和客户端创建时，v2 使用 `create_code_agent`，v1 使用 `v1::create_code_agent`。同一个服务句柄可分别调用 `client()`、`client_v1()`、`data_client()` 和 `data_client_v1()`。

`ClientOptions.base_url` 接受服务根地址或对应版本的 API 前缀，例如 `http://127.0.0.1:8765` 或 `http://127.0.0.1:8765/api/v2`。地址中的查询、片段或凭据会触发配置错误。
