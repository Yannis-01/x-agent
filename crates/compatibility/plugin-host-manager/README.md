# plugin-host-manager

内核一侧管理插件宿主单元进程（CodeAgentPluginHost 的 TS 运行时）的模块。

- 拉起：内核直接拉起 `node <运行时>/core/src/main.ts`，父进程为内核进程；单元与内核之间只有一条通道，Unix 上是继承的 fd 3（socketpair），Windows 上是内核建好、经 `CODEAGENT_UNIT_CHANNEL` 传路径的双工命名管道。单元只继承白名单环境变量。
- 按需：内核启动与会话创建都不拉起单元；生态首次提交消息时（该轮上下文组装之前）拉起并装载登记的插件；单元 60 秒（`CODEAGENT_EXTENSION_UNIT_IDLE_EXIT_S`，10～600）无调用且没有打开的会话时退出，下一次调用重新冷启动。
- 协议：单通道使用 C-B 1.0，握手只报 `1.0`。旧版 `0.2` 使用 fd 3/4/5 多通道，无法与新内核的单通道通信，因此不列入协商。升级与回滚需要使用匹配版本的 Core 和 PluginHost。消息类型与错误码来自 CodeAgentContracts 的 `boundary-wire`，错误回复必须携带 `error.data.code`。
- 分发：插件清单登记、hook patch 校验与应用、`service/call` 授权路由、事件游标与补投、取消、超时。
- 回调：hook、tool 的取消使用 JSON-RPC `id`，SDK 的取消使用数值 `serviceSeq`。内核按连接代次和编号匹配取消，并停止仍在执行的 SDK 路由。回调内反向调用的 `ctx.invoke` 携带原请求的十进制编号，后台调用省略该字段。`frame.stale` 合并统计作废后发出的反向调用，`budget.wall_clock` 由内核按到期的 hook 请求统计。
- 重启闸门：内核对单元意外退出、无归因的 Worker 重建和安全类单元的 Worker 重建计数。普通单元里有插件归因的重建计入该插件的嫌疑次数。滑窗默认 10 分钟，阈值 5 次，冷启动指数退避默认 1 秒起、60 秒封顶。达到闸门后进入 `Degraded` 并记 `unit.crash_loop`。内核从可信启动配置 `CODEAGENT_SECURITY_PLUGIN_IDS` 读取安全类名单，通过 `securityPluginIds` 握手下发。安全类插件不可用时保留权限链阻断。
- Worker 恢复：`worker/rebuilt` 带成功和失败名单，内核更新路由并按游标补投仍保留的事件。不可补投的范围通过 `event/truncated` 的 `cursor` 和 `through` 表示。收到 `event/replay_complete` 后恢复实时事件。
- 回收时先尝试 `unit/shutdown`，随后在 Unix 上向单元进程组发送 `SIGTERM`，250 毫秒后仍存活则发送 `SIGKILL`。主动脱离进程组的后代不在回收范围内。Windows 当前只回收直接启动的单元进程。两端都会结束 stderr 读取任务，即使后代仍持有写端。stderr 原文可能包含文件内容或凭据，因此只排空，不进入日志。
