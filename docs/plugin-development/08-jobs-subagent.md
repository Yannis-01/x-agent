# 08 · 后台任务与子代理边界

## 本章目标

区分插件内部的短期后台任务与宿主调度的持久工作。不要把 DSH 的 `ctx.jobs`、`job_*` 或子代理注册接口当作 CodeAgent 插件 API。

| 需求 | 处理方式 |
| --- | --- |
| 进程内轮询或维护缓存 | 绑定到 Cordis 代次，取消后停止并等待退出。 |
| 长度受控的能力调用 | 接收宿主的 deadline 与取消信号，按当前能力契约返回结果。 |
| 跨进程重启的长任务或代理委派 | 先核对宿主是否有对应的持久调度与授权接缝；不能用普通后台任务模拟。 |

## 如何管理一个代次内任务

在 `apply` 中取得 `ctx.cancellation()`，让任务在正常工作与取消之间选择；保存句柄，在 `ctx.effect` 的清理回调中等待退出。如果清理注册失败，主动停止刚启动的任务，避免泄漏。监听器可以用 `ctx.listen` 交给 runtime 自动撤回，但这不会自动清理另外启动的 Tokio 任务。

## 本地验收

```sh
cargo run --locked -p codeagent-plugin-tutorial --example events
cargo test --locked -p codeagent-plugin-tutorial
```

框架自身的生命周期回归在 CodeAgent-Cordis 仓库运行：`cargo test --locked -p cordis-rs --test lifecycle --test event_lifecycle`。

事件例子验证卸载前触发、卸载后不再触发。实现自己的后台任务时，还应验证卸载能够结束等待、重新启动不会留下两个任务、清理错误能够被观察。不要从任务里等待它所属 Fiber 完成卸载，这会让清理与任务彼此等待。
