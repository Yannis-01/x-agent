## 1. 会话归档、标签与状态栏组件

- [x] 1.1 Write tests for session-meta-tag：`normalize_tag` 边界（Test Design T1～T5）、写入读取清除（T6）、拒绝原因文本（T7）、保留字门控（T8、T9）、归档通道（T10、T11）、旧槽位墓碑（T12）
- [x] 1.2 Implement session-meta-tag：契约常量与 `SessionMetaTagApi`、`SessionMetaTagService` 槽、校验与读写实现、`pre/session-meta-change` 门控、Cordis 适配与登记
- [x] 1.3 Write tests for session.update：`tag` 与 `time.archived` 分发、标签错误映射、服务缺席（Test Design T14～T17）
- [x] 1.4 Implement session.update 分发：session-controller 把 `tag` 交给标签服务、`time.archived` 交给归档服务，提交顺序与错误映射按 D2
- [x] 1.5 Write tests for session-archive：归档与列表过滤（T13）、服务错误（T22）、删除报告（T23）、`DELETE` 端点归属（T24）、标题生成等待（T21）、过期清理
- [x] 1.6 Implement session-archive：归档通道、删除编排与删除报告、`DELETE` 端点迁入、`time.archived` 投影、标题生成等待、过期清理函数与阻塞点 TODO
- [x] 1.7 Write tests for session-statusline：路由注册（T25）、错误映射（T26）、简报取数（T27）
- [x] 1.8 Implement session-statusline：v2 端点、简报组装与请求体回退、未配置命令时的响应与阻塞点 TODO
- [x] 1.9 Write tests for bootstrap：挂载三个组件后的真实回环 HTTP 黑盒（Test Design T18～T20）
- [x] 1.10 Implement bootstrap 装配并完成验证：挂载顺序按 D9；fmt、check、test、clippy 全部通过

## 2. 评审反馈：删除端点位置、未打开会话的写入与定期清理

- [x] 2.1 Write tests for `DELETE` 端点回归会话插件：挂载与不挂载归档插件时的端点归属与删除结果（Test Design T24）
- [x] 2.2 Implement `DELETE` 端点回归会话插件：`session_http.rs` 注册端点并在请求时解析归档服务，删除 `session_archive_http.rs`，恢复各测试的路由计数
- [x] 2.3 Write tests for session-meta 离线写入：未登记会话的写入与删除、普通写入仍要求活跃登记、正在关闭时拒绝、并发写入按转录顺序叠加（T28、T29）
- [x] 2.4 Implement session-meta 离线写入：`SessionMetaApi` 新增带默认实现的离线写入方法，`SessionMeta` 实现不经门闩的提交链路
- [x] 2.5 Write tests for 未打开会话的标签、归档与改名（标签与归档插件的装配用例、标题插件用例、黑盒重启场景 T30）
- [x] 2.6 Implement 标签、归档与用户命名走离线写入；移除「未在本进程打开的会话无法归档」的 TODO
- [x] 2.7 Write tests for 定期清理：默认关闭、配置为 0 关闭、正整数开启、配置变更在下一个周期生效、插件停止后停止（T31～T33）与 `cleanupPeriodDays` 取值规则
- [x] 2.8 Implement 定期清理：声明并读取 `cleanupPeriodDays`，归档插件启动属于本运行代次的清理任务
- [x] 2.9 更新 openspec 设计、规格与任务并通过 strict 校验；在独立的构建目录里完成 fmt、check、test、clippy 与 rustdoc 验证
- [x] 2.10 拣选 !254 中「迁移脚本按包目录的相对路径嵌入」的提交：`build.rs` 改为按 `CARGO_MANIFEST_DIR` 解析的相对路径，新增用例核对嵌入的迁移清单与内容（D12）

## 3. 状态栏命令的执行

- [x] 3.1 Write tests for `statusLine` 配置项与命令执行：配置项声明（T34）、配置解析（T35）、配置了命令时的标准输入与响应（T36）、命令失败与未执行（T37）、黑盒（T38）、命令超时（T39）、调用方放弃等待（T40）
- [x] 3.2 Implement 状态栏命令的执行：本插件注册 `statusLine`，按会话工作目录读取 `command` 与 `padding`，把简报写进标准输入并经 `SubprocessExecutorService` 执行；`disableAllHooks` 为真时不执行；工作区信任判断标 TODO 后直接执行（D8）
- [x] 3.3 更新 openspec 设计、规格与任务并通过 strict 校验；在独立的构建目录里完成 fmt、check、test、clippy 与 rustdoc 验证
