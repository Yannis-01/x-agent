# Core 业务插件的环境变量

`environment_management` 只管理业务插件主动提供给用户的环境变量配置。声明按插件、精确变量名和可写作用域授权。两个插件需要同一个变量时各自注册，一方获准写入不改变另一方的权限。

## 依赖边界

业务插件只依赖 `environment-management-contracts`。契约提供 `Field`、`Scope`、`IntegerRule`、`Declaration` 和 Cordis 服务接口。环境插件内部的 `registry` 管理声明和授权，`store` 管理临时值，`host` 负责访问进程与操作系统。挂载配置 `EnvironmentConfig` 不提供注册、目录查询或读写方法。

## 和 Settings 的关系

Settings 和环境变量各自注册。业务插件可以只支持其中一种，也可以分别声明两种入口。环境插件不会把 Settings 键自动转换成变量名，写入环境变量也不会改写 Settings 文件。若两种配置影响同一行为，业务插件负责定义和测试冲突规则。例如权限插件会同时检查自己的禁用开关和 Settings 策略，任一来源禁止时均不能开启绕过模式。

系统路径探测、启动器交接参数、内部调试状态和独立更新程序不进入用户配置目录。既有内部读取保持原行为，历史调用清单只用于限制新增直接访问。新增内部状态通过参数或服务传递。子进程环境构建不由本插件管理。

## 从哪里查定义

在仓库中搜索变量名，先看消费方的 `src/env_access.rs`。运行时通过 `EnvironmentRegistry::catalog()` 取得当前有效的声明。每条记录含所属组件和运行实例、变量名、声明文件和行号、敏感标记、说明、数值约束与可写范围。目录不保存值，禁止将变量值写进日志。

查找例子可以参考 [真实启动检查](../../../bootstrap/tests/unit/service/launch_context.rs)。`CODEAGENT_MODEL_TOKEN` 由 `model_providers` 声明，`CODEAGENT_OTLP_BEARER_TOKEN` 由 `observability_service` 声明。

## 内置组件的同步构造函数

在消费方的 Cargo 清单里加入 `environment-management-contracts = { workspace = true }`，在 crate 根中声明私有的 `mod env_access;`。以下代码放进该模块。

```rust
use environment_management_contracts::Field;

const TIMEOUT: &str = "MY_PLUGIN_TIMEOUT_MS";

environment_management_contracts::declare!(
    crate::PLUGIN_ID,
    Field::new(TIMEOUT).integer(100..=60_000, 5_000).description("请求超时毫秒数"),
    Field::new("MY_PLUGIN_TOKEN").sensitive(),
);

pub(crate) fn timeout_ms() -> std::io::Result<Option<u64>> {
    ENVIRONMENT.integer(TIMEOUT)
}
```

`declare!` 只收集声明。宿主在 Cordis 中为每个内置消费方建立独立的注册组件，通过 `EnvironmentRegistry` 注册，`ENVIRONMENT` 的读取最终通过这个组件的 `EnvironmentProvider` 执行。宿主等待所有组件就绪，任意注册失败都会阻止业务启动。内置声明随环境宿主启停，允许业务插件挂载前构建配置。需要随单个业务插件卸载而撤销的注册使用下节接口。

`read` 保留操作系统字符串和服务错误。未注册或未设置返回 `Ok(None)`，已设置空串返回 `Ok(Some(""))`。整数声明在缺值或格式无效时使用已声明的默认值，未注册仍然返回 `None`。只有允许使用缺省值的兼容路径才使用 `var_os` 和 `var`，它们会把服务不可用映射成缺值。

## 运行时插件与写入

在 `inject` 中按需依赖 `EnvironmentRegistry`、`EnvironmentProvider` 和 `EnvironmentWriter`。在 `apply` 中使用当前 `PluginRunContext`，通过 Cordis 注册和访问。以下示例在调用方已声明三项依赖时写入一个临时变量。

```rust
use cordis_plugin_sdk::PluginRunContext;
use environment_management_contracts::{
    EnvironmentProvider, EnvironmentRegistry, EnvironmentWriter, Field, Scope,
};
use std::{ffi::{OsStr, OsString}, io};

fn configure(ctx: &PluginRunContext) -> io::Result<Option<OsString>> {
    const NAME: &str = "MY_PLUGIN_MODE";
    let fields = [Field::new(NAME).writable(Scope::Temporary)];
    ctx.get::<EnvironmentRegistry>().map_err(io::Error::other)?
        .call(|registry, _| registry.register_fields(ctx, &fields))
        .map_err(io::Error::other)??;
    ctx.get::<EnvironmentWriter>().map_err(io::Error::other)?
        .call(|writer, _| writer.write(ctx, Scope::Temporary, NAME, Some(OsStr::new("dev"))))
        .map_err(io::Error::other)??;
    ctx.get::<EnvironmentProvider>().map_err(io::Error::other)?
        .call(|provider, _| provider.read(ctx, Scope::Temporary, NAME))
        .map_err(io::Error::other)?
}
```

同一调用方重复注册相同定义是幂等操作。一个批次内有冲突时整批拒绝。未注册或未获对应作用域授权的写入返回 `PermissionDenied`。注册随对应的调用方或环境服务退役而撤销。卸载不会撤销已经写入的值。

| 作用域 | 读取 | 写入及删除 |
| --- | --- | --- |
| `Temporary` | 先取 Core 进程内覆盖值，再取当前进程继承的值 | 覆盖在同一 Core 进程的已注册读取方间共享。传 `None` 清除覆盖值，恢复继承值 |
| `User` | Windows 当前用户持久值 | 写入或删除用户级注册表项中的对应值 |
| `System` | Windows 本机持久值 | 按当前账户已有权限修改，权限不足直接返回错误 |

Windows 持久值保留原有字符串类型，读取时不展开 `%NAME%`。变更后通知系统，不回写当前进程。其他平台的持久读写返回 `Unsupported`。临时值不调用 `set_var` 和 `remove_var`，也不会自动注入子进程。

用户配置里的 `apiKeyEnv` 由 `model_custom` 通过配置来源校验后，按单次读取以独立身份注册精确名称，读取完成立即撤销。普通读取不继承这次权限。排查此类变量时查用户模型配置及 `model_custom` 的解析逻辑，静态目录不保留用户凭据名。

## 启动与验证

Bootstrap 仅装配环境服务。CLI 启动本地服务时，在该服务的 Cordis 运行时中先挂载环境插件并等待声明就绪。模型插件自行读取和校验手动启动令牌，遥测插件自行解析 OTLP 配置。校验通过后，同一运行时继续装配原生 Loader 和业务插件。数据库仍按照原有顺序打开。直接调用 LocalService 的宿主在原有插件装配阶段挂载。独立 launcher 和 updater 不参与挂载。

测试可在开发依赖中启用 `codeagent-plugin-environment-management` 的 `test-support` 功能并调用 `ensure_test_environment()`。卸载测试应自行控制插件生命周期。

```sh
python -B scripts/check_plugin_boundaries.py
cargo test --locked -p environment-management-contracts -p codeagent-plugin-environment-management
cargo check --workspace --all-targets --locked
```
