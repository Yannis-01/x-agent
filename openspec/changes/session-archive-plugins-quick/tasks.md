## 1. 会话归档、标签与状态栏组件

- [x] 1.1 Write tests for session-meta-tag：`normalize_tag` 边界（Test Design T1～T5）、写入读取清除（T6）、拒绝原因文本（T7）、保留字门控（T8、T9）、归档通道（T10、T11）、旧槽位墓碑（T12）
- [x] 1.2 Implement session-meta-tag：契约常量与 `SessionMetaTagApi`、`SessionMetaTagService` 槽、校验与读写实现、`pre/session-meta-change` 门控、Cordis 适配与登记
- [x] 1.3 Write tests for session.update：`tag` 与 `time.archived` 分发、标签错误映射、服务缺席（Test Design T14～T17）
- [x] 1.4 Implement session.update 分发：session-controller 把 `tag` 交给标签服务、`time.archived` 交给归档服务，提交顺序与错误映射按 D2
- [x] 1.5 Write tests for session-archive：归档与列表过滤（T13）、服务错误（T22）、删除报告（T23）、`DELETE` 端点归属（T24）、标题生成等待（T21）、过期清理
- [x] 1.6 Implement session-archive：归档通道、删除编排与删除报告、`DELETE` 端点迁入、`time.archived` 投影、标题生成等待、过期清理函数与阻塞点 TODO
- [x] 1.7 Write tests for session-statusline：路由注册（T25）、错误映射（T26）、简报取数（T27）
- [x] 1.8 Implement session-statusline：v2 端点、简报组装与请求体回退、未配置命令时的响应与阻塞点 TODO
- [ ] 1.9 Write tests for bootstrap：挂载三个组件后的真实回环 HTTP 黑盒（Test Design T18～T20）
- [ ] 1.10 Implement bootstrap 装配并完成验证：挂载顺序按 D9；fmt、check、test、clippy 全部通过
