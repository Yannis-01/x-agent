## 1. 日期只经附件进入模型

- [x] 1.1 Write tests：`env_info_simple` 不再含日期、极简提示词只含产品名与工作目录；首次收集写首日正文、同日不重复、昨日附件写变化正文、子代理只跳过用量类；序列化带 `system-reminder` 包裹与 `DO NOT mention` 提示
- [x] 1.2 Implement：`context_prompt.rs` 的 `env_info_simple` / `simple_prompt` 去掉日期
- [x] 1.3 Implement：`self_retained.rs` 的正文口径（首日 / 跨日）、`last_date_change_date` 解析、`DateChangeSerializer` 的 `system-reminder` 包裹；`date_change` 改用消息侧判定
- [x] 1.4 Implement：`context_attachments/mod.rs` 的日期提醒放行到子代理会话（用量类仍只对主线程），并发预留位改为插件实例字段
- [x] 1.5 Implement：`session/created` 改为 `parallel` 分发并等待订阅方（`SessionEventSink::created` 异步化，create/fork 都等待）；context-attachments 订阅该事件写首日/跨日日期附件；轮次收集保留兜底
- [x] 1.6 Update tests：session-management 的收集/序列化/请求装配/生命周期用例与 bootstrap 真实服务黑盒用例按新正文与包裹更新；新增创建期收集与"create 返回前已落盘"黑盒
- [x] 1.7 Verify：`openspec validate --strict`、fmt、workspace check、clippy 无新增、`cargo test -p codeagent-plugin-session-management`、bootstrap 黑盒、`check_plugin_boundaries` / `check_test_layout`
