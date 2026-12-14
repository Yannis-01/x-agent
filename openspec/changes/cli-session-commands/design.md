## Context

`SessionService` 由 `session` 插件发布，要求 `TranscriptService` 和 `SessionMetaService` 在场。服务端在 `mount_context` 里按 transcript → meta → session 的顺序装配，数据落在 `{data-dir}/.cac/projects/`。

## Decisions

- **按需挂载由宿主完成。** `cli-session-commands` 定义 `SessionBackend` 和 `SessionHost` trait；bootstrap 用 `BuiltinPluginHost::install` 依次挂载四个插件，结束时按逆序 `retire`。
- **数据目录锁。** 与其他业务命令组一致，执行前 `lock_data_dir`。
- **`sessions list` 默认按当前项目过滤。** 省略 `--all` 时把 CLI 进程的当前工作目录作为 `directory` 传给 `ListSessionsParams`；`--all` 时 `scope=all`。
- **`log` 不注册。** 设计要求按会话打包日志归档（zip），Core 没有日志归档后端；不用转录读取改写成"输出 JSON 行"，避免偏离命令含义。
- **`sessions delete` 幂等。** 不存在的会话返回 `removed=false`、退出码 0。

## Validation

- `cargo test -p codeagent-plugin-cli-session-commands`
- `cargo test -p codeagent-core --test product_cli`
- `python -B scripts/check_ssot_layout.py`
- `python -B scripts/generate_core_plugin_catalog.py --check`
