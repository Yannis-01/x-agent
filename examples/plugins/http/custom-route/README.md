# 插件自定义 HTTP 接口

[plugin.rs](plugin.rs) 是完整的插件实现。它在 `apply()` 中注册 `GET /api/v2/plugin-demo/missing`，处理函数通过 `ApiError::not_found` 返回标准 SDK 错误信封。

```json
{"error":{"code":"not_found","error_code":"plugin_demo.record_not_found","message":"Demo record not found"}}
```

注册时传入的 `&ctx` 将路由绑定到当前插件实例。宿主调用 `fiber.dispose().await` 卸载插件时，Cordis 会自动撤销路由。

宿主接入时，通过 `mount_http_plugin` 将注册器传给插件。下面的 `service` 是已创建的 `LocalService`。

```rust
let fiber = service
    .mount_http_plugin(PluginId::from("tutorial.custom-http"), HttpExample, |http| http)
    .await?;
fiber.ready().await?;

// 宿主运行期间，凭据有效的请求会收到插件返回的 404。
// 卸载时等待框架完成路由撤销。
fiber.dispose().await?;
```

卸载后访问同一路径，宿主返回 `404 server.route_not_found`。
