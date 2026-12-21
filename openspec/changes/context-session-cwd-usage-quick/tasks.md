## 1. 会话关闭事件 cwd

- [x] 1.1 Write tests：关闭事件载荷 `cwd` 等于关闭时当前目录
- [x] 1.2 Implement：`finish_dispose` 在移除注册表条目前读取当前目录

## 2. 模型路由目录兜底

- [x] 2.1 Write tests：无 workspace 标识会话 `cd` 后模型路由命中新目录工作区
- [x] 2.2 Implement：模型路由兜底改取 `get_cwd`

## 3. 分叉继承真实目录

- [x] 3.1 Write tests：来源会话 `cd` 后落盘与内存分叉继承真实目录
- [x] 3.2 Implement：`fork_source_cwd` 使用 `get_session_cwd`，未登记来源按转录 cwd 元数据事实回退 init 目录；
  init、内存上下文与 `created.cwd` 同源

## 4. hook-management cwd 缓存

- [x] 4.1 Implement：订阅 `session/cwd_change` 刷新会话 cwd 缓存

## 5. 黑盒测试

- [x] 5.1 新增 `crates/core/bootstrap/tests/integration/session_cwd_blackbox.rs`：真实 `LocalService` + 回环 HTTP，
  创建于 A、`cd` 到 B、fork 继承 B、关闭事件 `cwd` 为 B，断言转录落在 B 项目目录
- [x] 5.2 黑盒通过：`cargo test -p core-bootstrap --test integration -- session_cwd_blackbox`

## 6. 验证与收尾

- [x] 6.1 `cargo test -p codeagent-plugin-session-management --lib` 与受影响集成/插件测试
- [x] 6.2 `cargo fmt --check` / `cargo clippy` / `cargo doc`
- [x] 6.3 `python -B scripts/check_test_layout.py`、`python -B scripts/check_plugin_boundaries.py`
- [x] 6.4 `openspec validate context-session-cwd-usage-quick --strict`
