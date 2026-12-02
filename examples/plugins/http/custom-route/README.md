# 插件自定义 HTTP 接口

[plugin.rs](plugin.rs) 是完整的插件实现。它在 `apply()` 中注册报价接口 `POST /api/v2/plugin-demo/projects/{project}/estimate`。同一个 handler 用 `Path` 读取项目名，用 `Query` 读取可选的布尔参数 `include_details`，用 `Json` 读取工时和每小时单价（分）。假设 `BASE_URL` 是服务地址，`TOKEN` 是访问令牌：

```sh
curl -X POST "$BASE_URL/api/v2/plugin-demo/projects/alpha/estimate?include_details=true" \
  -H "Authorization: Bearer $TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{"hours":3,"hourly_rate_cents":12500}'
```

```json
{"project":"alpha","total_cents":37500,"details":{"hours":3,"hourly_rate_cents":12500}}
```

省略 `include_details` 或传 `false` 时，仅返回 `project` 和 `total_cents`。零工时或金额溢出返回 HTTP 400 和 `plugin_demo.invalid_estimate`。

示例另有 `GET /api/v2/plugin-demo/missing`，处理函数通过 `ApiError::not_found` 返回标准 SDK 错误信封。

```json
{"error":{"code":"not_found","error_code":"plugin_demo.record_not_found","message":"Demo record not found"}}
```

示例在 `inject()` 中通过 `.require::<HttpServerService>()` 声明强依赖。HTTP 服务缺失时插件处于 `Pending`；服务就绪后，Cordis 调用 `apply()`，插件从当前服务取得注册器。服务撤回后插件回到 `Pending`，重新发布时会向新路由表注册。

示例从 `codeagent_plugin_http_server` 一处导入 `HttpServerService`、`Method`、`StatusCode` 和 `ApiError`。需要遵守工作区 L2 依赖边界的内置业务插件可从共享契约 `agent_plugin_http` 导入相同类型。

在仓库根目录运行 `cargo check -p codeagent-plugin-tutorial --example custom-http-route` 可编译示例。

注册时传入的 `&ctx` 将路由绑定到当前插件实例。宿主调用 `fiber.dispose().await` 卸载插件时，Cordis 会自动撤销路由。

宿主接入时，通过 `mount_plugin` 挂载样例。下面的 `service` 是已创建的 `LocalService`。

```rust
let fiber = service
    .mount_plugin(PluginId::from("tutorial.custom-http"), HttpExample, ())
    .await?;
fiber.ready().await?;

// 挂载期间，GET /api/v2/plugin-demo/missing 返回插件定义的 404；有效报价请求返回 200。
// 卸载时等待框架完成路由撤销。
fiber.dispose().await?;
```

卸载后访问同一路径，宿主返回 `404 server.route_not_found`。
