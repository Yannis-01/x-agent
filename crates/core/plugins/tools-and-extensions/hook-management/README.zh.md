# CodeAgent 声明式 Hooks

[English](README.md)

本 crate 负责声明式 hook 的配置、匹配、执行、合并，以及代次与会话清理。公共端口和类型化事件定义在 `hook-management-contracts` 中；本 crate 不挂载 HTTP 路由，也不拥有 agent、工具与审批的调用点。

## 执行与所有权边界

- 只有在实际移除在线条目时，释放注册才会推进其作用域代次。旧的 disposer 无法移除替代注册。
- settings 快照与运行时注册独立管理。配置服务发布 `config.changed` 后刷新公共 CWD 快照，未冻结的会话随之更新。开启 `hook.sessionFrozenSnapshot` 的会话保留原版本，收到 `session/reload` 后同步。
- 为兼容原插件与设计基线，普通 `async:true` 命令有意忽略 handler 超时和前台请求截止时间。会话结束与插件退役仍会取消它们并回收进程资源。`asyncRewake` 仍受超时约束。MR49-002 作为有记录的设计选择保留，不实现为行为变更。
- 子进程可能关闭 stdin 而不读取。写入与关闭时的 BrokenPipe 不会覆盖其退出状态或 stdout/stderr。
- 每个 environment 生产者写入由本次调用独占的暂存文件，内容由已提交的会话状态初始化。只有成功解码且已授权的输出才会原子提交；失败或取消时丢弃暂存。子进程可见的 ENV_FILE 路径有意限定在本次调用内。
- Unix 环境读取使用 O_NOFOLLOW 和 O_NONBLOCK，随后校验已打开的描述符为普通文件。
- 配置解析与来源摘要使用同一份捕获的字节。重新校验时用该摘要对照当前文件。未绑定的 pin 可由受信会话注册者绑定；已绑定的 pin 不能再重绑到另一会话。
- 重写按完成顺序、针对原始工具输入求值，随后再编码其净补丁。删除对象后再重新创建，不得继承已被删除的原始成员。
- HTTP 响应体优先采用完整 JSON 文档，同时保留设计要求的旧式「最后一个非空行 JSON」回退。命令输出保留其原有的最后非空行协议。
- 通知退役在与保护所有写入相同的锁下永久关闭该代次。

## 检查

`cargo test -p codeagent-plugin-hook-management --locked --offline`

`cargo clippy -p codeagent-plugin-hook-management -p hook-management-contracts --all-targets --locked --offline -- -D warnings`

使用满足依赖 MSRV 的工具链。开发机使用显式的 `--ignore-rust-version` 覆盖；仅 Unix 的 FIFO 覆盖需要 Unix CI。

对原始工具输入的正常修改不会报为竞争 hook 冲突。上下文溢出在环境提交之前完成，因此产物写入失败不会导致一次失败的调用仍带有已提交的环境变更。
