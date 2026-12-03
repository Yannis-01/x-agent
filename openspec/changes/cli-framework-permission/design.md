## Context

权限插件在配置插件的读写服务都可用时，发布 EditPermissionRulesService；它还始终发布 ListAvailablePermissionModesService。CLI 命令在独立于服务端的运行时里执行，因此需要在 CLI 运行时里挂载这两个插件才能调用这些服务。

## Goals / Non-Goals

目标：用户可以通过 CLI 列出权限模式、列出规则、新增规则和删除规则，结果直接反映在配置文件中。

不做：会话权限模式的查询和切换（依赖运行中的服务端会话）、审批请求的列出与回复、设计里列出的权限相关启动参数、auto-mode 命令组。

## Decisions

- **契约随插件放置。** 请求、回复、PermissionBackend 和 PermissionService 是 permission 命令自身的扩展点，定义在插件 crate 内，不进入共享契约。bootstrap 作为该插件的直接消费方依赖它。
- **命令形式。** 命令框架的子命令最多两段，因此新增和删除规则使用 permission add-rule 与 permission delete-rule，规则通过 --tool、--content、--behavior 描述。
- **挂载位置。** 与服务端一致，由 bootstrap 手工挂载内置插件。配置插件先于权限插件挂载，权限插件随后发布规则增删查服务；数据端口的实现在执行时解析这些服务。
- **可编辑来源。** 命令只接受用户、项目和项目本地三种配置来源，与权限插件的规则增删查接口一致。

## Risks / Trade-offs

- 任何 CLI 命令启动时都会初始化配置插件和权限插件，包括读取配置文件。
- bootstrap 多了对权限插件的直接依赖和对它的装配。

## Validation

- cargo test -p codeagent-plugin-cli-permission-commands
- cargo test -p codeagent-core --test product_cli（在临时目录里读写用户配置）
- python -B scripts/generate_core_plugin_catalog.py --check
- python -B scripts/check_ssot_layout.py
- python -B scripts/check_plugin_boundaries.py
