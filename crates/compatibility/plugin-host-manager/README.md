# plugin-host-manager

内核一侧管理插件宿主单元进程（CodeAgentPluginHost 的 TS 运行时）的模块。

- 拉起：内核直接拉起 `node <运行时>/core/src/main.ts`，父进程为内核进程；单元与内核之间只有一条通道，Unix 上是继承的 fd 3（socketpair），Windows 上是内核建好、经 `CODEAGENT_UNIT_CHANNEL` 传路径的双工命名管道。单元只继承白名单环境变量。
- 按需：内核启动与会话创建都不拉起单元；生态首次提交消息时（该轮上下文组装之前）拉起并装载登记的插件；单元 60 秒（`CODEAGENT_EXTENSION_UNIT_IDLE_EXIT_S`，10～600）无调用且没有打开的会话时退出，下一次调用重新冷启动。
- 协议：消息类型来自 CodeAgentContracts 的边界契约 `boundary-wire`，通道的分帧与编解码由 `external-wire::boundary` 完成。
- 分发：插件清单登记、hook patch 校验与应用、`service/call` 授权路由、事件游标与补投、取消、超时。
