## Context

`SkillCatalogService` 和 `CommandCatalogService` 由 `skill` / `command` 插件发布，分别使用 `SkillConfig::for_data_dir` 和 `CommandConfig::for_cwd` 装配。它们的操作是同步的，不依赖模型或工具运行时。

## Decisions

- **两个独立 crate。** 技能和命令是两个业务插件、两个 Service 槽，按既有约定各自一个 L2 插件。
- **按需挂载由宿主完成。** 命令组定义 `SkillBackend` / `CommandBackend` trait；bootstrap 用 `BuiltinPluginHost::install` 挂载业务插件，结束时通过 `loader.retire` 注销。
- **数据目录锁。** 与其他业务命令组一致，执行前 `lock_data_dir`。
- **`skills delete --scope` 默认 user。** 删除按作用域进行；其他作用域不存在同名资产时返回未安装。
- **不注册 `skills add` / `command add`。** Core 的目录服务没有写入接口；安装由 `plugin marketplace` 完成，不在这两个命令组重复实现。

## Validation

- `cargo test -p codeagent-plugin-cli-skill-commands`
- `cargo test -p codeagent-plugin-cli-command-commands`
- `cargo test -p codeagent-core --test product_cli`
- `python -B scripts/check_ssot_layout.py`
- `python -B scripts/generate_core_plugin_catalog.py --check`
