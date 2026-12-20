## 1. 业务层将改绑纳入成功条件

- [x] 1.1 Write tests for `cd`：作用域改绑失败返回 `Migration`、目录/转录/元数据回滚、无事件、清掉失败后可重试成功
- [x] 1.2 Implement `CwdScopeSwitch` 返回 `Result<(), String>` 与 `SessionMetaCwd` 改绑失败回滚（含按需回滚 cwd 元数据、不发布事件、返回 `Migration`）
- [x] 1.3 Implement `CordisScopeSwitch` 绑定失败时恢复原工作区并返回错误，更新模块与契约注释

## 2. 装配级回归

- [x] 2.1 Write plugin test：作用域观察者拒绝 B，`cd B` 报错且绑定/目录/转录/元数据保持 A；撤掉拒绝后重试成功改绑到 B 并发布事件
- [x] 2.2 运行相关测试与格式/布局/openspec 校验
- [x] 2.3 提交
