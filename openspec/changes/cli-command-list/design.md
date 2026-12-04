## Context

支持的非交互命令为：serve、-p/--print、-v/--version、-h/--help、--acp、--add-dir、docs、privacy、gateway、mcp、agents、skills、command、plugin、auth、models、sessions、logger。CLI 只做命令适配：模块发布了服务接口才实现命令，不在 CLI 里补写业务逻辑。

## Decisions

- **只适配已有服务。** 逐项核对后，当前能适配的只有 plugin validate：插件管理模块的 PluginManagerService 提供包校验方法，挂载它只需要默认的主机兼容配置，信任根沿用启动入口已有的构建函数。
- **命令拼写。** 命令组按设计同时接受 plugin 和 plugins；子命令和命令名区分大小写，按小写书写。标记的缩写沿用命令框架已有的声明方式，例如 -v、-V、-h。
- **读文件属于适配。** 命令读取用户给出的包文件并把字节交给服务，不解析包内容。

## 暂不适配的命令

| 命令 | 原因 |
|---|---|
| models | 模型目录服务由服务端启动时按配置装配，CLI 进程内取不到独立可用的实例 |
| sessions | 会话目录和删除服务依赖服务端打开的数据存储，CLI 进程内无法独立取得，且会与服务端争用数据目录 |
| plugin 的其他子命令 | 已安装插件的清单由服务端启动时生成，没有独立的服务接口 |
| mcp、agents、skills、command、gateway、acp、logger | 没有对应模块的服务接口 |
| docs、privacy | 没有模块提供内容来源 |
| -p/--print、--acp、--add-dir | 依赖交互执行入口或尚未实现的服务进程 |

## Validation

- cargo test -p codeagent-plugin-cli-plugin-commands
- cargo test -p codeagent-core --test product_cli
- python -B scripts/generate_core_plugin_catalog.py --check
- python -B scripts/check_ssot_layout.py
- python -B scripts/check_plugin_boundaries.py
