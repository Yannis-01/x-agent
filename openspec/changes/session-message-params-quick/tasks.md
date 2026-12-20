# `session.messages` 查询参数落实任务

## 1. 参数解析与消息模块拆分

- [x] 1.1 Implement：新增 `src/plugin/codeagent/session_http/messages.rs`，`MessagesQuery` 按
  `SessionMessagesQuery` 解析全部 10 个参数，`session_http.rs` 改为引用该模块并保留共享错误辅助。
- [x] 1.2 Implement：把既有消息投影、合并、父消息归属、工具结果合并、pre-compact 展示读取迁入消息
  模块，缺省参数响应保持逐字段一致。

## 2. 参数语义

- [x] 2.1 Implement：`limit` 形状校验与游标分页（`before`/`after`/`around` 互斥、未知游标 400、
  计算 `cursor.previous`/`cursor.next`）。
- [x] 2.2 Implement：`role=user|all` 过滤；`directory`/`workspace` 互斥归属断言与规范化比较。
- [x] 2.3 Implement：`skipGlobalScan=true` 跳过未登记会话的全局恢复（保留 `parentSessionId` 精确
  打开）。
- [x] 2.4 Implement：`expandSubagent=true` 枚举下级子代理会话并合并消息（独立渲染、稳定排序）。

## 3. 测试与验证

- [x] 3.1 Write tests：`tests/plugin/http.rs` 覆盖参数形状、归属断言、角色过滤、分页游标、
  互斥/未知游标与 `skipGlobalScan`。
- [x] 3.2 Write tests：`tests/plugin/http.rs` 覆盖 `expandSubagent=true/false` 的父子会话消息
  展开、角色过滤与分页组合。
- [x] 3.3 Write tests：新增 `apps/server/tests/session_message_params.rs`，真实 Core 组合根 +
  真实 TCP HTTP + 真实 JSONL 覆盖全部参数、父子会话展开与重启后的 `skipGlobalScan` /
  `parentSessionId` 定位。
- [x] 3.4 Verify：`cargo test -p codeagent-core --test session_message_params` 全绿；
  `cargo check -p codeagent-plugin-session-management --lib --test plugin`、
  `cargo test -p codeagent-plugin-session-management --test plugin` 新增用例全绿；`cargo fmt` 已执行、
  改动文件 clippy 无新增告警、`python -B scripts/check_test_layout.py` 与
  `python -B scripts/check_plugin_boundaries.py` 通过。既有全量测试/工作区检查阻塞于基线问题
  （`session-management` 测试引用已移除的 `codeagent-plugin-session-state`；服务端集成测试引用
  旧 SDK 方法；3 个 `session` 存量用例仍按旧 UUID 校验断言），与本次改动无关。
- [x] 3.5 Verify：`openspec validate session-message-params-quick --strict`。
- [x] 3.6 Ship：单 commit 提交（`[Feature]` 标题与 commit 模板）。
