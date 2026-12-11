# 业务插件如何注册工作区配置

业务插件团队决定要公开哪些设置，并在自己的 crate 中维护字段声明、默认值、校验以及自身的格式兼容逻辑。配置插件提供注册表，按存储族（`settings.json` 与 `.cac.json`）与工作区层级合并各来源并协调文件写入。只有业务行为实际需要配置时才登记字段。选择稳定的逻辑路径，并明确谁读取它、缺省时怎么运行、哪些来源可以读写它。

## 在 Cordis 插件中登记

在业务插件的 `src/plugin.rs` 中，把 `ConfigSchemaRegistry` 加入已有的 `inject` 依赖，再在 `apply` 中取得注册服务并登记。正常启动 `serve` 时，宿主先装配配置插件，业务插件激活后即可登记字段。字段声明由业务插件自行维护。下面的代码只依赖 `cordis-plugin-sdk`、`core-contracts` 和 `core-services`。

下面是虚构的分页插件。它允许用户设置和项目设置修改每页条数，默认值为 20，合法范围为 1 到 100。

```rust
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext};
use configuration_and_feature_flags_contracts::settings::{FieldSpec, Registration, WritableSource};
use configuration_and_feature_flags_contracts::services::ConfigSchemaRegistry;
use std::{convert::Infallible, io};

const PLUGIN_ID: &str = "example_pager";

pub struct ExamplePager;

impl Plugin for ExamplePager {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        PLUGIN_ID
    }

    fn prepare(&self, _: ()) -> Result<(), Self::PrepareError> {
        Ok(())
    }

    fn inject(&self, _: &()) -> InjectSpec {
        InjectSpec::none().require::<ConfigSchemaRegistry>()
    }

    async fn apply(&self, ctx: PluginRunContext, _: &()) -> Result<(), Self::ApplyError> {
        let registry = ctx
            .service_snapshot::<ConfigSchemaRegistry>()
            .map_err(io::Error::other)?;
        let page_size = FieldSpec::integer("pageSize")
            .range(1.0, 100.0)
            .default_value(20)
            .writable_in([WritableSource::User, WritableSource::Project]);
        registry
            .register_fields(Registration::new(
                PLUGIN_ID,
                [FieldSpec::object("examplePager").properties([page_size])],
            ))
            .map_err(io::Error::other)
    }
}
```

使用业务插件的稳定 ID 作为 owner，一次提交全部字段。插件声明的逻辑路径或存储路径若与其他非内置 owner 冲突，整次登记失败；跨存储族（`settings.json` 与 `.cac.json`）的顶级键严格互斥。先登记，再发布依赖这些字段的业务服务，可让依赖方在取得服务时看到完整声明。

同一 owner 重复提交相同声明是幂等的，Cordis 重新执行 `apply` 时可以再次登记。引擎比较字段及其顺序、存储族、作用域、校验和投影标识等。注册表随引擎存活，卸载业务插件后原声明仍在。要为同一 owner 部署更改过的声明，需使用新的引擎实例。

## 选择字段、存储族与作用域

- **命名和可见性。** 示例的逻辑路径是 `examplePager.pageSize`。对象默认只公开 `properties` 中声明的子项，文件里未登记的键在修改已知字段时保留，通用配置接口无法通过这些路径读写它们。`.open()` 让该对象接纳额外子键，仅在插件确实支持动态键时使用。用 `.private()` 标记应从公开视图隐藏的字段；私有字段与自定义脱敏逻辑（如 `env` / `headers`）只有通过 `for_owner(PLUGIN_ID)` 才能读取未脱敏原值。`.shared()` 可声明共享键，允许其他模块读取并共同维护。
- **存储族自动分流。** 字段默认归属于 `StorageFamily::Settings`（`settings.json` / `settings.local.json`）；调用 `.in_cac_json()` 可将其路由到 `StorageFamily::CacJson`（用户目录固定为 `~/.cac.json`，项目目录为 `{project}/.cac.json` 与 `{project}/.cac.local.json`；`UserLocal` 无 `.cac.json` 文件）。`.cac.json` 族字段不会导出到 `settings.schema.json`。
- **默认值和来源限制。** 默认值进入优先级最低的插件层，文件层可以仅提供一部分字段。文件中显式保存的 `null` 会屏蔽低层值。删除本层键后可以重新继承。`.writable_in(...)` 限定写入目标；`.readable_in(...)` 限定允许读取的来源；`.only_in(...)` 可同时收紧读写作用域（例如仅限 `[User]`，防止项目层覆盖安全相关状态）。
- **业务校验与格式兼容。** `Registration::new` 默认按字段声明校验。需要跨字段约束时，使用 `.with_validator(rule_id, validate)` 接管校验。可先调用配置插件 `settings` 模块的 `validate_registered_fields` 复用同一份声明，再追加业务诊断。`Some(source)` 表示校验单层中已提供的字段，`None` 表示校验合并后的公开值。诊断使用从根开始的逻辑路径，消息应可安全公开。配置模块在加载文件时始终保持只读，不再执行内置数据迁移；旧格式兼容由对应业务模块读取后自行转换并写回。

## 打开工作区并读写配置

首次启动时，配置插件在用户配置目录（可通过 `CODEAGENT3_CONFIG_DIR` 指定）补建缺失的 `settings.json`，初始内容仅包含指向 `./settings.schema.json` 的 `$schema`。如果插件已接纳用户层配置，同一 Core 进程重启 Settings 时发现文件缺失，会按外部删除处理，审查通过后发布 `ConfigChanged`。

插件导出的 `settings.schema.json` 带有标识生成方的 `$comment`，仅包含非私有的 `settings.json` 族字段，字段注册变化时会更新。目录里已有其他同名文件时，插件保留原文件并记录警告。旧版本生成的无标记 schema 也会保留。确认其用途后可将它移走，插件会自动重试导出。

登记的字段对同一 Core 的所有工作区生效。使用方在 `inject` 中声明 `SettingsProvider`，通过 `bind_workspace(WorkspaceBinding { root, directory, enabled_sources, flag_document }).await` 打开工作区。传入当前工作区的根目录和工作目录。两个可选参数分别用于选择文件来源和传入临时配置，均可传 `None`。在工作区存续期间保留返回的 `BoundWorkspace`，多次读写均传 `&workspace`。同一组输入共享快照，最后一个绑定释放时，配置插件回收对应快照和文件监听。若只需要读取/写入用户层（如启动前的信任状态或用户主题），可直接调用 `SettingsProvider::read_user()` / `SettingsWriter::write_user(...)`（或其 `.for_owner(PLUGIN_ID)` 视图），无需先绑定工作区。

`read_config(&workspace, None)` 返回最终配置、各层配置及哈希；`read_config(&workspace, Some(source))` 返回指定层和最终配置的哈希。`SettingsProvider::for_owner(PLUGIN_ID)` 返回绑定所属方的读取视图，包含私有字段和未脱敏内容。

需要修改配置时，使用 `SettingsWriter`（或 `SettingsWriter::for_owner(PLUGIN_ID)`）：
- `write_fields(&workspace, WriteFields { source, hash, mutation })` 按乐观锁提交变更（遇到 `LayerHashConflict` 时重读该层并重试）；
- `apply_mutation(&workspace, source, mutation)` 直接按当前磁盘状态合并修改；
- `write_user(mutation)` 在无工作区句柄时直接写入用户层（自动分流到 `settings.json` 或 `~/.cac.json`）。

当动态对象键包含 `.`（例如项目目录路径 `projects["D:/Projects/my.repo"]`）时，请使用 `SettingsEdit::SetPath { segments, value }` / `SettingsEdit::RemovePath { segments }` 按路径段数组精确读写（与点号分隔的 `Set` / `Remove` 区分，其中数组字段与对象字段均按声明替换而非隐式追加）。

配置模块的各个进程通过同一把文件锁串行提交，仅锁被修改的文件；读取文件无需获取文件写锁。写入时先准备并同步临时文件，在原子替换前复核目标的文件身份、状态和内容哈希。检测到外部编辑后会中止写入。如果编辑器直接保存文件且未使用此锁，它仍可能在最后一次复核与系统替换操作之间写入。需要严格避免覆盖的调用方应通过配置写入接口提交。

保存项目本地配置时，模块会维护项目根目录的 `.gitignore`，分别按需确保 `.cac/settings.local.json` 与 `.cac.local.json` 被正确忽略。只有大小写会改变判断结果时，模块才调用 Git 查询该工作树实际生效的 `core.ignoreCase`。

同一工作区句柄可以服务多个会话。新增声明或已接纳的文件变更会使相关工作区快照失效，下次读取可取得新视图。可参考[注册与投影测试](tests/settings_catalog.rs)和[工作区读写测试](tests/workspace_settings.rs)。
