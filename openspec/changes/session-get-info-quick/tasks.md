## 1. session.get 返回前 waterfall

- [x] 1.1 Write tests：`SessionInfoGetEvent` 事件名（Test Design T1）、`session.get` 的 waterfall 与无订阅方（T2、T3）
- [x] 1.2 Implement：契约新增 `SessionInfoGetEvent` 并导出；`session_http::get` 返回前派发 waterfall
- [x] 1.3 运行 fmt、check、test、clippy 与 rustdoc 验证，确认无新增告警
- [x] 1.4 Write tests：权限模式黑盒（T5～T7）——创建时指定、切换后查询、重启后查询，字段位置在顶层 `permission_mode` 且与 `metadata.permission_mode` 一致
