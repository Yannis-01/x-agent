## Context

支持的非交互命令包括 serve、-p/--print、-v/--version、-h/--help、--acp、--add-dir、docs、privacy、gateway、mcp、agents、skills、command、plugin、auth、models、sessions、logger。CLI 只做命令适配。

## Decisions

- **只适配已有服务。** plugin validate 调用插件管理模块的包校验；-p/--print 调用 agent-runtime 的提交与等待接口，并在结束后停止服务。
- **复用服务端装配。** 无头模式通过与服务端相同的启动函数装配模型、工具和存储，不另写装配逻辑；只监听回环地址的临时端口，不输出监听地址。
- **模型和权限交给运行时。** 命令不检查模型配置，也不处理工具审批；运行结果原样呈现。
- **命令拼写。** plugin 命令组同时接受 plugins；-p 与 --print 等价；命令名区分大小写。

## 暂不适配的命令

| 命令 | 原因 |
|---|---|
| models | 模型目录服务由服务端启动时装配，CLI 进程内取不到独立可用的实例 |
| sessions | 会话目录和删除服务依赖服务端打开的数据存储 |
| plugin 的其他子命令 | 已安装插件的清单由服务端启动时生成，没有独立的服务接口 |
| mcp、agents、skills、command、gateway、acp、logger | 没有对应模块的服务接口 |
| docs、privacy | 没有模块提供内容来源 |
| --acp、--add-dir | 依赖尚未实现的服务进程或交互执行入口 |
| 逐 token 和逐轮流式输出 | 逐轮回复没有接口；逐 token 输出可经事件总线取得，尚未接入 |

## Validation

- cargo test -p cli-framework
- cargo test -p codeagent-plugin-cli-plugin-commands
- cargo test -p codeagent-plugin-cli-headless-commands
- cargo test -p codeagent-core --test product_cli
- python -B scripts/generate_core_plugin_catalog.py --check
- python -B scripts/check_ssot_layout.py
- python -B scripts/check_plugin_boundaries.py
