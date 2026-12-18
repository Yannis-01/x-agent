# prompt 模型持久化与分叉响应投影：任务

## 1. `prompt_async` 模型写回会话选模

- [x] 1.1 Write tests：`crates/core/plugins/session-controller/tests/plugin.rs` 增加选模写入替身与
  用例——请求带模型时受理后写入会话选模、本次 Run 的 `presenter.model` 与请求一致；不带模型不写；
  写失败仍返回 202 且不写。
- [x] 1.2 Implement：`src/api/prompt_async.rs` 在 `run_agent` 受理成功后，对请求显式给出的模型调用
  `TranscriptModelWriter::set`；空 `modelID` 跳过；服务缺席记 debug，写失败记 warn 且不影响回执。

## 2. 分叉响应的会话投影

- [x] 2.1 Implement：把 `dispatch_info_get_waterfall` 从 `session.rs` 的 `session_http` 子模块移到
  `plugin/codeagent/session_view.rs`（`pub(super)`），日志 target 与「分发失败返回原始投影」的
  语义保持不变；`session_http::get` 改用共享派发。
- [x] 2.2 Write tests：`tests/integration/codeagent_session_fork_http.rs` 新增假
  `SessionInfoGetEvent` 订阅方插件，断言 v1 与 v2 的分叉响应都带上订阅方注入的字段，且与该会话的
  `GET /session/{id}` 一致；无订阅方时响应不新增补齐字段。
- [x] 2.3 Implement：`plugin/codeagent/session_fork.rs` 在 `apply` 里取 `context.context().root()`
  传给 `session_fork_http::register`；端点返回前对 `session_json` 派发 waterfall。

## 3. 端到端与黑盒

- [x] 3.1 Write tests：`crates/core/bootstrap/tests/integration/model_catalog.rs` 新增
  `prompt_model_is_persisted_and_inherited_by_the_fork`（带模型 `prompt_async` 后会话详情与分叉
  响应都读到该模型）与 `fork_request_uses_the_model_inherited_at_the_cut`（回环模型接入上观察真实
  出站请求：锚点分叉会话用继承的 `model-b` / `key-b`，普通新会话对照用默认 `model-a` / `key-a`）。
- [x] 3.2 Write tests：既有的分叉选模用例补断言——分叉响应顶层 `model` 等于最新 / 锚点处的选模。

## 4. 验证与收尾

- [x] 4.1 Verify：`cargo test -p codeagent-plugin-session-controller`、
  `cargo test -p codeagent-plugin-session-management`、
  `cargo test -p core-bootstrap --test integration model_catalog` 全绿。
- [x] 4.2 Verify：`cargo check --workspace --all-targets --locked` 通过；`rustfmt --check` 改动
  文件无差异；`cargo clippy --all-targets`、`cargo doc --no-deps` 改动文件无新增告警；
  `python -B scripts/check_test_layout.py`、`python -B scripts/check_plugin_boundaries.py` 通过。
- [x] 4.3 Review：复核带模型 / 不带模型 / 写失败三种输入的回执与副作用，确认分叉响应与会话查询
  响应字段一致；清理本任务产生的临时产物。

## 5. 验证记录

- `cargo test -p codeagent-plugin-session-controller`：通过（含新增 3 个选模写回用例）。
- `cargo test -p core-bootstrap --test integration model_catalog`：22 passed / 0 failed，其中
  `prompt_model_is_persisted_and_inherited_by_the_fork` 与
  `fork_request_uses_the_model_inherited_at_the_cut` 通过；后者在真实回环模型接入上观察到分叉会话
  的推理请求携带继承来的 `model-b` / `key-b`，普通新会话对照为默认 `model-a` / `key-a`。
- `cargo test -p codeagent-plugin-session-management`：通过。
- `cargo test -p codeagent-plugin-session-management --test integration codeagent_session_fork_http`：
  5 passed / 0 failed（新增 `fork_route_projects_domain_fields_like_the_session_endpoint`）。
- `cargo check --workspace --all-targets --locked`：通过（仅既存告警）。
- 说明：`core-bootstrap` 集成测试依赖生成的 SDK 绑定，先跑 `scripts/export_openapi.py` 与
  `scripts/generate_rust_sdk.py`（产物在忽略目录，不入库）。
