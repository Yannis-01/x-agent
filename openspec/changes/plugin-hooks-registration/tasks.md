## 1. 插件钩子来源注册

- [x] 1.1 Write tests：source_id 不含路径分隔符且区分版本/Global/Project/Local/根摘要；默认实现返回 Unavailable；公开索引不含 token；引擎自算 content_hash；专用分区不被 replace 清除；共享 generation 使旧 recheck 失效；token 条件注销、同 lease prune 与 retire_plugin_owner；原子替换；Local>Project>Global、最长根、tombstone、无组件不参与、子目录匹配；注册失败保留旧钩子；受管 Plugin 受 disableAllHooks 过滤而通用 Plugin 不变；功能结果保留协议元数据/context_artifact 并剥离 Allow/updated_*/effects
- [x] 1.2 Implement：契约新增 `PluginHookScope`/`PluginHookSource`/`PluginHookRegistration`/`PluginHookIndexEntry` 与 Result API（register/unregister/prune/retire_owner/plugin_hooks）；引擎实现专用分区、共享 generation、原子替换、token/owner、引擎哈希、快照过滤/优先级/tombstone、受管与通用区分、功能结果限制
- [ ] 1.3 Write tests：仅 hooks 成员、未知顶层键忽略、command/PowerShell 白名单与空白校验、16MiB/32 文件、空/null/缺成员/空列表/空目录/缺文件、多文件聚合、占位符全字段展开与限额、hook id 命名空间与重复拒绝、损坏/禁用/卸载/升级/索引丢失/prune 清理、退役 token 保护、索引读取失败重试、component_errors 原因码可查询
- [x] 1.4 Implement：plugin-management 加载 hooks 组件、仅对有组件的安装按范围/根注册（含 inline version 回退）、失败 tombstone、注册失败保留旧条目、owned token 注销、同 lease prune、retire_plugin_owner 与失败守卫；`component_errors` 契约与 Global 用户层细分留作后续
- [x] 1.5 Verify：端到端用内联插件目录（Global）验证 `/api/v2/hooks` 出现插件钩子与 disableAllHooks 写入；项目子目录/Local 优先级/disable 过滤/token 注销用引擎集成测试覆盖；运行 check、布局/边界检查与相关测试
