## 1. 命令与支持清单对齐

- [x] 1.1 移除 permission 命令组及其挂载、目录登记、测试和文档。
- [x] 1.2 核对支持清单中每个命令的模块服务接口。
- [x] 1.3 命令框架允许顶层标记携带一个值。
- [x] 1.4 新增 cli_plugin_commands 插件，注册 plugin validate，别名 plugins。
- [x] 1.5 新增 cli_headless_commands 插件，注册 -p/--print，并在 bootstrap 中接通提交、等待和停机。
- [x] 1.6 补充测试，更新文档。
- [x] 1.7 适配 -p 的 --model、--system-prompt、--system-prompt-file、--tools/--allowed-tools、--disallowed-tools、--replay-user-messages。
- [ ] 1.8 接入逐 token 流式输出。
