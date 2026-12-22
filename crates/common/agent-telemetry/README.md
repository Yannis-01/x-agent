# 业务诊断事件

业务插件在依赖中声明 `agent-telemetry.workspace = true`。原有日志和业务事件继续保留。新增埋点放在已做出业务决策的位置，只读取现有数据，不增加网络、磁盘、服务查找或额外业务请求。

```rust
agent_telemetry::event!(
    Error,
    "permission_evaluation_failed",
    session_id = input.caller().session_id(),
    optional_turn_id = input.origin().turn_id().map(|id| id.as_str()),
    call_id = call.call_id.as_str(),
    error_type = permission_error_type(&error),
);
```

- 第一个参数选择 `Debug`、`Info`、`Warn` 或 `Error`，第二个参数使用固定字符串字面量。字段由 `Diagnostic` 的具名方法限制。只传入来源明确的业务 ID、静态错误分类和已批准的数值。没有接收者时不会求值字段，因此参数表达式必须没有业务副作用。
- `Scope::run(session, run).during(future)` 在当前异步执行路径建立作用域。用 `Scope::current().turn(turn)`、`.tool(call)`、`.model()` 和 `.context()` 细化归属。创建异步任务之前捕获作用域，例如 `tokio::spawn(Scope::current().during(work))`。跨通道回调优先使用已有的显式业务 ID，不能在公开消息或接口中添加字段来传递作用域。
- 不构造 Trace ID 或 Span ID。OTel 插件按活动操作匹配，缺失或有歧义时保留可确定的最粗范围。新接收者不接收旧作用域的事件。没有全局日志订阅器、落盘器或外部端点配置。
- 在仓库根目录执行 `cargo test --locked -p agent-telemetry -p codeagent-plugin-otel-telemetry`。验证并行和跨任务归属、重载隔离、关停排空、内存与持久化出口。配置及排障见[遥测插件说明](../../core/plugins/observability/otel-telemetry/README.md)。
