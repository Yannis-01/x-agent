# 会话 HTTP 兼容回退任务

## 1. 定位

- [x] 1.1 Locate：`session_http.rs` 的 `count_param` 拒绝负数 `limit`。
- [x] 1.2 Locate：`context_http.rs` 对未知会话经 `ensure_context_open` 返回 404 或物化后返回实际用量。
- [x] 1.3 Locate：`session_diff_http.rs` 的 `target` 对未知会话返回 404。

## 2. 代码修改

- [x] 2.1 Implement：`limit` 负数/非有限值按未传处理，保留 offset/start/end 校验。
- [x] 2.2 Implement：`session.context` 未知会话返回默认上下文且不物化。
- [x] 2.3 Implement：`session.diff` / `working-tree-diff` 未知会话回退 directory 或当前目录。

## 3. 测试与验证

- [x] 3.1 Write tests：更新/新增插件 HTTP、集成与黑盒用例。
- [x] 3.2 Verify：运行相关测试、真实 HTTP 黑盒、rustfmt、clippy、测试布局与插件边界检查。
- [x] 3.3 Verify：`openspec validate session-http-compat-fallback-quick --strict`。
- [x] 3.4 Ship：单 commit 提交并创建 PR。
