## 1. permission 命令

- [x] 1.1 建立 cli_permission_commands crate，登记插件清单并重新生成目录。
- [x] 1.2 实现请求与回复类型、PermissionBackend、PermissionService、PermissionHostPlugin 和 PermissionCommandGroupPlugin。
- [x] 1.3 写命令组测试：注册的命令、参数校验、经真实编排器分发到数据端口、缺少数据端口时的失败结果。
- [x] 1.4 bootstrap 在 CLI 运行时里挂载配置插件和权限插件，并提供数据端口的实现。
- [x] 1.5 进程级测试覆盖模式的列出、规则的列出、新增和删除。
- [x] 1.6 更新 docs/cli-framework.md 与 docs/plugin-boundaries.md。
