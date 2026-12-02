# P1 接口复核缺陷

历史记录，描述 Core 范围收敛和登录解耦前的复现与回归。当前映射见 [测试任务](test-tasks.md)。

| 缺陷 | 权威行为 | 修订前复现 | 回归 |
|---|---|---|---|
| 发行版使用 Cargo 版本定向 | 插件篇 §3.1.6.10 的 `cli_version` 使用产品版本 | 发布版本与 Cargo 版本不同，产品版本规则返回 false | `feature_flags_follow_core_startup_and_account_changes` 使用注入的构建版本 |
| 无法从正常入口开启轮询 | 系统规格功能特性 8 允许显式开启 | `FF_ENABLE_AUTO_REFRESH=true` 仍得到 `None` | 进程环境配置测试及 Cordis 停表时钟测试 |
| 账号属性 setter 与 getter 分离 | 插件篇 §1.3 的读写删除操作作用于值表 | 通过 setter 更新账号，再读取仍得到初始快照 | Cordis 属性接口测试 |
| collector unwind 传播 | 插件篇 §1.3 要求保留旧值并继续求值 | 单个 collector panic 使收集结束 | Cordis collector 失败隔离测试 |
| 无法解码的远端值启用已注册开关 | 插件篇 §1.1 要求解析失败降级 | 畸形 JSON 命中后走注册 true 默认值 | `malformed_remote_value_does_not_enable_a_registered_flag` |
| 旧响应无发布点账号围栏 | P1 账号切换要求旧响应不能更新内存或磁盘 | watch 优先取消和同步提交之间存在窗口 | 宿主拒绝 SDK 发布许可后，内存与磁盘快照保持不变 |
| SDK 超时与 401 | SDK 篇 §3.4、§6.5 和 §13.5 | 大于默认值的超时被截断，超限 401 被归为不可用 | `configured_timeout_can_exceed_the_default`、`unauthorized_status_takes_precedence_over_the_response_body_limit` |
| 保存组错误归因 | SDK 篇 §4.6–4.7 只对缺失组适用 fail-open | 已存在的不支持组从索引丢失，误沿缺失组路径命中 | 直接求值、缓存求值和 SDK 入口对照 |
