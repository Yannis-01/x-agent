# Core 环境变量

`environment_management` 统一管理 Core 自己读取和写入的宿主环境变量。基本单位是「消费方、精确变量名、可写作用域」。两个插件都使用 `PATH` 时各自声明。给其中一个插件授予写权限，不影响另一个插件的授权。一般业务偏好仍使用 Settings。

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

Bootstrap 创建 Tokio 前只允许读取 `CODEAGENT_TOKIO_WORKER_THREADS`、`TOKIO_WORKER_THREADS` 和 `CODEAGENT_TOKIO_MAX_BLOCKING_THREADS`。随后环境插件接管同一进程实例。CLI、独立更新程序及本地服务都须先挂载环境插件。测试若直接调用同步构造函数，可在开发依赖中启用 `codeagent-environment-host` 的 `test-support` 并调用 `ensure_test_host()`，验证卸载的用例应自行管理宿主生命周期。

```sh
python -B scripts/check_plugin_boundaries.py
cargo test --locked -p codeagent-environment -p codeagent-plugin-environment-management -p codeagent-environment-host
cargo check --workspace --all-targets --locked
```
