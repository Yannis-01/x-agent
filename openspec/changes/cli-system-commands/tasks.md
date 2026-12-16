## 1. 健康检查

- [x] 1.1 Flag 命令组增加 `HealthCheckService` 端口和 `HealthCheckHostPlugin`，注册 `--health-check` 并加入 `PUBLIC_COMMAND_IDS`。
- [x] 1.2 bootstrap 发布 `product_releases::health_check` 到端口，`--help` 列出该 flag。
- [x] 1.3 补充 flag 组测试：flag 注册、端口缺失时的失败、端口存在时的成功与失败。

## 2. 规格生成

- [x] 2.1 新增 `cli-system-commands` crate，注册 `generate [--output <path>]`，加入工作区、插件清单和布局检查。
- [x] 2.2 bootstrap 挂载命令组；`generate` 省略 `--output` 时把规格写入命令结果，给出时写文件。
- [x] 2.3 补充命令组测试和进程级测试，更新 `docs/cli-framework.md` 与 `cli-command-list` 的暂不适配表。
