## 1. `cd` 目标目录解析

- [x] 1.1 Write tests：`cd_resolves_the_target_directory`（T1）与 `cd_idempotent_target_reports_the_resolved_directory`（T2）
- [x] 1.2 Implement：`session_meta_cwd` 的目录解析（字面消解 + 真实路径兜底 + 去掉 verbatim 前缀），校验返回解析结果；契约文档补解析语义
- [x] 1.3 运行 fmt、check、clippy、test 与 rustdoc 验证，确认无新增告警
