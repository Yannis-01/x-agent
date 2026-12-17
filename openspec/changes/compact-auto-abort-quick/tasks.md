# 自动压缩随 Run 中止任务

## 1. 会话状态与取消

- [x] 1.1 `AutoCompactTrackingState` 登记在途压缩所属的 Run 与令牌：`begin_compaction(run_id)`
  返回令牌，已中止的 Run 内令牌直接处于已取消状态；守卫析构时清空。
- [x] 1.2 `CompactAuto::on_run_aborting`：记下已中止的 Run，取消同一 Run 的在途令牌，取消
  发生时记一条 info 日志。
- [x] 1.3 轮次开始入口带上 `run_id`，移除独立令牌与过期的 TODO。

## 2. 插件适配

- [x] 2.1 `CompactAutoPlugin` 订阅 `agent.aborting` 与 `loop.aborting`，交给 `on_run_aborting`。

## 3. 测试

- [x] 3.1 单元测试：同 Run 中止取消令牌、他 Run 中止不取消、中止后开始即取消。
- [x] 3.2 压缩替身按请求令牌取消；生命周期辅助支持指定 Run；
  `tests/support/agent_runtime_events.rs` 增加中止事件的外层构造。
- [x] 3.3 新增 `tests/codeagent_compact_auto/abort.rs`：在途压缩被中止后轮次放行、他 Run 中止
  不打断、中止先到不调用引擎、新 Run 不受影响、`loop.aborting` 同样生效。
- [x] 3.4 压缩主流程对请求令牌的响应：`tests/integration/codeagent_compact/cancellation.rs`，
  引擎不返回时令牌取消后以 `Aborted` 结束且不改写会话（修复所依赖的既有行为，此前无覆盖）。
- [x] 3.5 真实插件栈黑盒：`tests/integration/session_compact_auto_abort_blackbox.rs`，真实
  agent-runtime、会话、上下文、compact 与 compact-auto，模型与引擎为替身；经 agent-runtime 的
  abort 接口中止后 Run 以被中断结束、压缩以 `Aborted` 收尾且不改写会话，下一个 Run 照常压缩。
  夹具 `support::real_process.rs` 增加 `assert_started`：缺依赖的插件会停在 `Pending`。

## 4. 验证

- [x] 4.1 `openspec validate compact-auto-abort-quick --strict`。
- [x] 4.2 rustfmt、clippy、`session-management` 的单元与集成测试、测试布局与插件边界脚本。
  改动的文件在 clippy 下零告警；`cargo check --workspace --all-targets --locked` 受本检出缺失
  `clients/agent-client-sdk/rust/src/gen` 生成物阻塞，`codeagent_compact_prepare` 测试目标在本
  分支基线上即不编译（事件外层改造后未跟进），均与本改动无关。
- [x] 4.3 黑盒用例的反向验证：去掉插件里的两处中止订阅后该用例失败（Run 在中止后仍停在压缩上，
  等待超时），恢复后通过。
- [x] 4.4 真实 HTTP 黑盒：用本分支构建 `codeagent`，以 `serve` 启动并用真实模型对话，自动压缩进行中
  调 `POST /api/v2/session/{id}/abort`。修复后中止请求发出 0.14 秒会话即回到空闲，被中止的压缩没有
  写入会话；同一会话随后的 Run 照常压缩并回复。用不含本改动的构建走同一流程：中止请求被受理后
  压缩仍跑完（约 47 秒）并把摘要写进会话，会话才回到空闲。
- [x] 4.5 压缩背后的模型请求确实被切断（同一 HTTP 黑盒，采样服务进程到模型网关的 TCP 连接）：一次自动
  压缩会向模型发出两个请求。修复后中止请求发出 0.2 秒内这些连接全部关闭，之后没有新的模型请求；
  不含本改动时同样的连接在中止后保持 ESTABLISHED，直到压缩跑完才释放。
