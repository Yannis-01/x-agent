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

全局配置接口（v1 和 v2）允许读写未登记的顶层字段，默认存入用户的 `settings.json`。每次更新整体替换该字段的 JSON 值，保留空对象、数组顺序、重复项和嵌套的 `null`，顶层字段传 `null` 表示删除。文件中已有的未登记字段也会出现在查询结果、写入回执和全局变更通知中。敏感字段应在插件初始化时显式登记并标为 `.private()`。

登记过的逻辑路径和存储路径占用各自的顶层键，子字段继续按声明校验、投影和脱敏。文件元数据 `$schema`、模型选择、请求作用域和会话标识等保留字段不作为扩展保存。项目配置和插件按作用域读写的规则保持不变。

- **命名和可见性。** 示例的逻辑路径是 `examplePager.pageSize`。对象默认只公开 `properties` 中声明的子项，文件里未登记的键在修改已知字段时保留，通用配置接口无法通过这些路径读写它们。`.open()` 让该对象接纳额外子键，仅在插件确实支持动态键时使用。用 `.private()` 标记应从公开视图隐藏的字段；私有字段与自定义脱敏逻辑（如 `env` / `headers`）只有通过 `for_owner(PLUGIN_ID)` 才能读取未脱敏原值。`.shared()` 可声明共享键，允许其他模块读取并共同维护。
- **存储族自动分流。** 字段默认归属于 `StorageFamily::Settings`（`settings.json` / `settings.local.json`）；调用 `.in_cac_json()` 可将其路由到 `StorageFamily::CacJson`（用户目录固定为 `~/.cac.json`，项目目录为 `{project}/.cac.json` 与 `{project}/.cac.local.json`；`UserLocal` 无 `.cac.json` 文件）。`.cac.json` 族字段不会导出到 `settings.schema.json`。
- **默认值和来源限制。** 默认值进入优先级最低的插件层，文件层可以仅提供一部分字段。文件中显式保存的 `null` 会屏蔽低层值。删除本层键后可以重新继承。`.writable_in(...)` 限定写入目标；`.readable_in(...)` 限定允许读取的来源；`.only_in(...)` 可同时收紧读写作用域（例如仅限 `[User]`，防止项目层覆盖安全相关状态）。
- **业务校验与格式兼容。** `Registration::new` 默认按字段声明校验。需要跨字段约束时，使用 `.with_validator(rule_id, validate)` 接管校验。可先调用配置插件 `settings` 模块的 `validate_registered_fields` 复用同一份声明，再追加业务诊断。`Some(source)` 表示校验单层中已提供的字段，`None` 表示校验合并后的公开值。诊断使用从根开始的逻辑路径，消息应可安全公开。配置模块在加载文件时始终保持只读，不再执行内置数据迁移；旧格式兼容由对应业务模块读取后自行转换并写回。

## 打开工作区并读写配置

宿主可用 `SettingsPlugin::with_startup_settings` 注入本次启动的 `StartupSettings`。工作区未显式提供 `flag_document` 时继承启动文档，显式提供时使用工作区的文档。绑定指定的文件来源会与启动时的来源范围取交集。空范围仍保留插件默认值和 Flag。Flag 排在其他层之后，已注册字段校验失败时整层无效，仅保留状态、哈希和诊断。全局公开视图也应用启动 Flag，用户层直接读写仍使用原始持久化文件。参见[启动参数与会话隔离](../../../../../docs/cli-framework.md#本次启动的设置)。

Core 启动时按 `CODEAGENT3_SETTINGS_DIR`、`CODEAGENT3_CONFIG_DIR`、`~/.cac` 的顺序选择第一个非空目录，直接在该目录下读写和监听用户 `settings.json`。覆盖目录须为绝对路径。显式注入 `SettingsPaths` 的宿主仍按注入的路径工作。用户 `settings.local.json` 和 `settings.schema.json` 继续使用 `CODEAGENT3_CONFIG_DIR` 或默认的 `~/.cac`。项目配置、附加配置和 `~/.cac.json` 的路径保持不变。

首次启动时，配置插件补建缺失的用户 `settings.json`，保留旧目录中的文件。初始内容仅包含 `$schema`，同目录时指向 `./settings.schema.json`，分目录时使用指向原配置目录中 Schema 的文件 URI。已有文件的 `$schema` 不会重写。工作区回退到主目录时，插件保护与用户层共用的文件，避免通过项目层写入用户配置。如果插件已接纳用户层配置，同一 Core 进程重启 Settings 时发现文件缺失，会按外部删除处理，审查通过后发布 `ConfigChanged`。

插件导出的 `settings.schema.json` 带有标识生成方的 `$comment`，仅包含非私有的 `settings.json` 族字段，字段注册变化时会更新。目录里已有其他同名文件时，插件保留原文件并记录警告。旧版本生成的无标记 schema 也会保留。确认其用途后可将它移走，插件会自动重试导出。

登记的字段对同一 Core 的所有工作区生效。使用方在 `inject` 中声明 `SettingsProvider`，通过 `bind_workspace(WorkspaceBinding { root, directory, enabled_sources, flag_document }).await` 打开工作区。传入当前工作区的根目录和工作目录。两个可选参数分别用于选择文件来源和传入临时配置，均可传 `None`。在工作区存续期间保留返回的 `BoundWorkspace`，多次读写均传 `&workspace`。同一组输入共享快照，最后一个绑定释放时，配置插件回收对应快照和文件监听。若只需要读取/写入用户层（如启动前的信任状态或用户主题），可直接调用 `SettingsProvider::read_user()` / `SettingsWriter::write_user(...)`（或其 `.for_owner(PLUGIN_ID)` 视图），无需先绑定工作区。

`read_config(&workspace, None)` 返回最终配置、各层配置及哈希；`read_config(&workspace, Some(source))` 返回指定层和最终配置的哈希。单层的 `values` 保留显式 `null` 和数组中的重复项。只有合并到最终配置时才应用屏蔽与数组去重规则。`SettingsProvider::for_owner(PLUGIN_ID)` 返回绑定所属方的读取视图，包含私有字段和未脱敏内容。

配置修改通过 `SettingsWriter` 或 `SettingsWriter::for_owner(PLUGIN_ID)` 提交。

- `write_fields(&workspace, WriteFields { source, hash, mutation })` 比对整层哈希，遇到 `LayerHashConflict` 时重读该层，再决定是否重试。
- `apply_mutation(&workspace, source, mutation)` 无需调用方提供哈希，按锁内读取的已接纳内容合并修改。
- `write_user(mutation, expected_hash)` 无需工作区句柄。传 `Some(hash)` 时检查版本，传 `None` 时使用与 `apply_mutation` 相同的规则。

外部修改的 settings 文件在通过 `ConfigChange` 审核前不能作为写入基线。即使调用方省略哈希，文件仍待审或已被拒绝时也会返回 `SourceBusy`。同层的 `.cac*.json` 文件不经过此审核。省略哈希时，如果检测到这份文件已有外部更新，插件会同步读取快照，即使本次修改没有改变文件，返回的哈希也可用于后续提交。同层任一文件损坏时无法计算完整哈希，应先修复文件再保存。

当动态对象键包含 `.`（例如项目目录路径 `projects["D:/Projects/my.repo"]`）时，请使用 `SettingsEdit::SetPath { segments, value }` / `SettingsEdit::RemovePath { segments }` 按路径段数组精确读写（与点号分隔的 `Set` / `Remove` 区分，其中数组字段与对象字段均按声明替换而非隐式追加）。

在两个文件都不存在时，单纯移除字段不会新建配置目录。需要保存时，同一层的写入先取得 settings 文件对应的 `.lock` 旁路锁，写入 `.cac*.json` 时再取得它的旁路锁，直至第二份文件提交完成。只改 `.cac*.json` 也需要能在对应 settings 目录创建或打开锁文件。普通读取无需获取写锁。写入时先准备并同步临时文件，在原子替换前复核目标的文件身份、状态和内容哈希。检测到外部编辑后会中止写入。如果编辑器直接保存文件且未使用此锁，它仍可能在最后一次复核与系统替换操作之间写入。需要严格避免覆盖的调用方应通过配置写入接口提交。

双文件写入的第一份已保存、第二份失败时返回 `PartialGlobal`。调用方应重读实际内容，核对第二份的提交状态后再处理剩余修改。即使只成功保存第一份，模块也会为其维护本地忽略规则。

保存项目本地配置时，模块会维护项目根目录的 `.gitignore`，分别按需确保 `.cac/settings.local.json` 与 `.cac.local.json` 被正确忽略。只有大小写会改变判断结果时，模块才调用 Git 查询该工作树实际生效的 `core.ignoreCase`。

同一工作区句柄可以服务多个会话。新增声明或已接纳的文件变更会使相关工作区快照失效，下次读取可取得新视图。可参考[注册与投影测试](tests/settings_catalog.rs)和[工作区读写测试](tests/workspace_settings.rs)。

## 远程开关

同一个 `SettingsPlugin` 默认发布 `RemoteSettingsProvider` 和 `RemoteSettingsWriter`。每次挂载从版本 0 的空 JSON 对象开始，同一次挂载的所有工作区共享一份内存快照。远程键无需登记，也不会进入普通配置、`settings.schema.json`、`/config` 或本地文件。只有实际负责查询的插件需要实现网络请求、登录状态处理和重试。没有查询插件时，读取方可以直接使用自己的默认值。

### 发布与读取

发布方在 `inject` 中声明 `RemoteSettingsWriter` 依赖，查询成功后用 `replace` 提交完整对象。缺席的旧键会被删除，`null` 是保留在对象中的 JSON 值。查询失败时不调用写入接口，原快照会继续生效。成功返回空对象和调用 `clear()` 效果相同。多个发布方共享同一份数据，最后一次成功替换决定全部内容。

读取方声明 `RemoteSettingsProvider` 依赖。顶层键按原文查找，点号和斜杠没有路径含义。`get` 获取原始值，`get_as::<T>` 解析为业务类型，`snapshot` 用于从同一版本读取多个键。专用开关和本地字段的对应关系由业务模块决定。要让远程值优先，使用 `get_or` 并传入本地生效值。远程明确下发的 `false` 或 `0` 会覆盖本地值，键缺失或类型不匹配才回退。服务不可用时返回错误。

```rust
use configuration_and_feature_flags_contracts::services::{
    RemoteSettingsDocument, RemoteSettingsProvider, RemoteSettingsWriter,
};
use cordis_plugin_sdk::PluginRunContext;
use std::error::Error;

fn publish(ctx: &PluginRunContext, data: RemoteSettingsDocument) -> Result<u64, Box<dyn Error>> {
    let writer = ctx.get::<RemoteSettingsWriter>()?;
    Ok(writer.call(|w, _| w.replace(data))??)
}

fn feature_enabled(ctx: &PluginRunContext, local: bool) -> Result<bool, Box<dyn Error>> {
    let reader = ctx.get::<RemoteSettingsProvider>()?;
    Ok(reader.call(|r, _| r.get_or("example.enabled", local))??)
}
```

### 感知更新

需要热更新的模块先用 `ListenerOptions::global()` 监听 `RemoteSettingsChanged`（`settings.remote.changed`），再读取初始快照。通知包含本次发布的 `revision`、新增或修改的顶层键 `changed_keys` 及删除的顶层键 `removed_keys`。通过 `change.affects("example.enabled")` 过滤后，重新读取当前值。事件不带配置值，也不会触发普通的 `config.changed` 或文件审核钩子。可参考[远程配置集成测试](tests/plugin/remote_settings.rs)。

相同内容的重复发布返回原版本，不发送事件。通知按版本顺序异步分发，回调读到的快照可能比事件更新。缓存业务状态时，应按快照版本防止旧值覆盖新值。每次重新绑定读取服务都要重读初始快照，从当前挂载的版本开始比较。插件卸载后，待分发的通知不再保证送达。

回调应尽快返回，避免在回调中等待下一次通知。通知积压时，非空写入可能返回 `SettingsError::SourceBusy`，版本和数据保持不变，发布方可稍后重试最新结果。队列为清空配置预留一个位置。

按账号查询时，发布方在切换账号时应终止旧请求并清空旧快照，避免延迟响应写回。插件卸载后旧服务停止接受读写，已取得的不可变快照仍可供在途调用使用。
