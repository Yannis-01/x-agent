# rust-cordis 问题与临时方案跟进

本台账跟踪插件开发中暴露的 rust-cordis 能力缺失、接口限制和实现缺陷，记录问题归因、负责人、临时方案及正式能力迁移。设计原则见[开发指南](developer-guide.md#11-从应有行为推导插件设计)，执行步骤见[功能开发 SOP](development-sop.md)。

历史验证结论按各跟进项记录的版本和范围理解；框架修复、插件迁移及最终验收分别确认，开放项保持原有状态。

Core 在线安装、首次业务绑定、管理界面和产品开发宿主接入的旧记录来自历史应用开发工作区，不能据此确认对应增量已在当前产品中交付。当前开发入口以[开发指南](developer-guide.md)及其所指向的源码为准；FU-004 另注明历史宿主入口与当前教程宿主的边界。

## 登记与责任

每项使用稳定编号 `CORDIS-FU-001`、`CORDIS-FU-002` 依次登记。编号贯穿插件适配代码注释、最小复现、测试、框架反馈和迁移记录；同一问题复用原编号。编号格式示例不代表已登记问题。

插件负责人负责问题复现、临时方案、反馈和后续迁移，直到本项关闭。rust-cordis 负责人负责确认框架归因、接口或实现方案及修复版本。存在宿主接线或共同设计问题时，同时注明对应责任。尚未找到具体负责人或尚未完成反馈的项如实标注待确认、待反馈，并由插件负责人继续跟进。

默认先通过有边界且可验证的 workaround 推进插件开发，记录行为差异和验收范围。临时方案尽量限制在适配层，保留长期设计及其验收标准。跟进项在交付后继续开放，直到按下述关闭条件完成修复、清理和最终验证。

## 状态与复查

| 状态 | 进入条件 | 下一步 |
|---|---|---|
| 已记录待定位 | 已记录需求差距、现象和当前证据 | 补充最小复现，确认插件、宿主或框架归因 |
| 待框架处理 | 已确认需要框架处理，记录负责人及待反馈或已反馈状态 | 完成反馈，跟进接口方案和修复版本；插件按记录使用临时方案 |
| 待插件迁移 | 框架已提供可用修复或正式接口 | 插件负责人验证修复，开始替换临时方案 |
| 迁移验证中 | 已接入正式能力，正在清理临时逻辑并验证最终状态 | 完成清理后重跑原复现与受影响回归，记录实际接入版本和最终提交 |
| 已关闭 | 已完成正式能力迁移，或已确认无需框架修复且原问题已解决；两条路径均须满足下述共同前置条件 | 保留最终归因、处理版本、最终提交及对应的验证环境、命令和通过结果 |

关闭的共同前置条件：完成临时代码、配置和补偿逻辑清理及文档更新；在清理后的最终提交状态下重新运行原最小复现和受影响回归并全部通过，记录实际修复或接入版本、最终提交、验证环境、命令和通过结果。无需框架修复的插件或宿主问题同样遵循先清理、再验证、后关闭的顺序，不能用清理前的结果关闭跟进项。

插件升级 rust-cordis、收到修复通知或对应接口合入时，复查关联开放项。尚未接入的框架修复继续标为待插件迁移；只有框架 issue 已关闭、插件仍使用 workaround 时不能关闭本项。

## 跟进项模板

发现具体问题时，将下列模板复制到本文件的“跟进记录”下，替换编号和字段。记录实际事实；未确认的归因、负责人和版本保留待确认标记。

```markdown

### CORDIS-FU-<编号> <问题标题>

- 状态：已记录待定位 / 待框架处理 / 待插件迁移 / 迁移验证中 / 已关闭

- 发现日期与关联需求：

- 受影响插件与代码位置：

- 插件负责人：

- rust-cordis 负责人及其他责任方：

- 问题环境：框架版本或提交、配置和运行条件

- 应有设计与期望行为：

- 实际行为、最小复现和证据：

- 归因：插件 / 宿主接线 / 框架能力或接口缺失 / 框架实现缺陷 / 待定位；附判断依据

- 反馈状态与记录：待反馈 / 已反馈；附 issue、讨论或实际反馈记录

- short-term workaround：实现位置、行为差异、影响范围及补偿验证

- long-term solution：正式能力应满足的设计、接口与验收标准

- 复查触发条件与下一步：修复版本、接口合入或升级时复查；注明执行人

- 实际修复与迁移：框架修复及插件接入的版本或提交、替换范围；无需框架修复时记录插件或宿主的修复版本或提交

- 关闭证据（两条路径均必填）：最终归因；临时代码、配置和补偿逻辑清理及文档更新完成后，最终提交状态下原复现与受影响回归的环境、命令和通过结果

```

## 跟进记录

### CORDIS-FU-007 DSH 插件接口复刻中的派发快照、动态反射与调用方追踪





- 2026-11-28 六项固定用途补齐：`Service.tracker` 的 ctx 归属由 `TraceContext::new_resource_group` 与 SDK acquire 承接，贡献按调用方精确代次独立清理。`ReflectView::props/store` 提供属性分类、全部 Realm 的服务数据/owner/位置诊断，`Context::event_listeners` 提供不取得执行权的登记元数据。新增 `InternalPlugin` 的加入、接受停止和移除通知；自身异步启动取消继续使用代次 cancellation，正常 Driver 在 Stopping 的同步前沿完成后才清理。固定 MCP 的 `internal/config` 名称冲突校验由既有类型化更新预审表达。实现和回归分别见 `service_tracker.rs`、`directory_inventory.rs`、`listener_inventory.rs`、`internal_plugin.rs`、`internal_config.rs`。框架负责人维护这些接口，插件负责人按明确的 Rust 类型、候选可见性和代次所有权迁移实际业务；任意 JS Proxy/next/可变内部表协议及实际插件端到端验收仍不因此关闭，FU-007 保持开放。
- 2026-11-28 低成本缺口补齐：新增 `FiberHandle::inject` / `InjectSpec::entries`，提供已提交依赖声明的独立元数据快照；已验证 Pending/Failed、更新准备与否决、提交后切换、最终退休及不授予服务访问权。固定 DSH 的 `internal/dispatch` 用于持久终端活动时拒绝所属会话的沙箱切换，已有 `on_any_dispatch` 与 `prepare_dispatch` 的同步检查完成该用途，本轮补充提交前状态不变、会话身份、全部派发入口及代次撤销回归。两项按固定源码用途计可用，不宣称可变 JS 字典或同名元事件协议已移植；反射目录、Tracker、其他内部控制事件和实际插件迁移仍分别跟进。
- 2026-11-28 固定用途确认：DSH 的 `Context.parallel` 是等待全部通知完成并聚合失败，现有 `emit_parallel` 已提供，新增回归覆盖同步/异步失败、panic、once、旧快照和卸载排空。`symbols.original` 的三个使用点用于保持原对象身份和去重，已有 `Traceable::original`/`Arc::ptr_eq` 对应；`Context.isolate` 的服务槽位用途已有类型化 Realm。客户端动态 Context 使用有限动词白名单，可显式映射到已有资源、监听、发布和 Timer 操作；当时尚缺的反射目录、Tracker、内部控制事件及 `Fiber.inject` 分别计缺口；后续补齐见本项顶部记录。具体业务插件移植尚未验收，内核负责人维护原语，插件负责人迁移调用并重跑业务回归；不关闭本项。



- 2026-11-27 追踪与服务通知补齐：`get_traceable`/`Traceable` 分开保存调用位置和定义位置，嵌套视图继续传播；`ServiceRef::trace` 在同步及异步调用期间保留精确发布的资源。`InternalService` 提供提交后 Realm 筛选和值快照，候选失败不发通知。原生回归见 `traceable.rs`、`internal_service.rs`；固定 DSH Agent 工厂 create/resume 的 Rust 迁移尚未执行，动态反射、associate/noShadow 协议保持开放。插件负责人负责迁移与临时逻辑清理，服务/事件内核负责人负责正式接口，具体人员仍待团队确认。

- 状态：派发快照的类型化准备、立即执行和失败隔离入口已补齐；动态反射及调用方追踪仍需逐用途定位，DSH 插件迁移尚未验收。



- 插件负责人：Session、Agent、Typert/Gateway 及相关业务插件维护负责人，具体人员待团队确认。

- rust-cordis 负责人及其他责任方：事件、服务与反射 SDK 维护负责人；跨语言协议由 Agent/宿主负责人共同确认，具体人员待团队确认。

- 问题环境：当前 Cordis 0.2.0 工作区，源码审查检查点见 `scripts/cordis_api_audit/build_native_review.py`；DSH 的宿主与客户端按各自 TypeScript 项目边界解析。

- 应有设计与期望行为：业务能在提交前选定监听快照，按所需同步前沿执行通知并分别隔离失败；远程接口能发现应暴露的服务描述；服务调用方及作用域身份能在调用和清理期间正确传递。

- 实际行为与证据：`Context::prepare_dispatch` 先执行检查，再返回监听快照和检查后参数，业务可在提交前准备、提交后通知；`EventDispatch::emit_now` 支持同步否决，`emit_now_contained` 在返回前执行同步监听及异步首次轮询，逐监听隔离并回报失败；`emit_parallel` 等待全部通知完成。沿用原 occurrence 的 once、退休及退出等待保护。`ReflectView` 仍没有 JS 动态反射表，通用 JS Proxy/trace 也没有逐用途的复刻证明。测试依据见 [准备派发回归](../crates/cordis/cordis-rs/tests/prepared_dispatch.rs) 和 [TS/Rust 对照场景](../scripts/cordis_api_audit/oracle/scenarios/dispatch.mjs)；最小场景对照不等于实际 DSH 插件迁移验收。

- 归因：派发用途确认为框架缺少公开的提交前检查准备和快照立即通知入口，现已复用原选择、执行登记和异步派发实现补齐。动态反射和调用方追踪继续待定位；按实际插件用途确认 SDK 与框架的边界。

- 反馈状态与记录：已在本聊天和本台账反馈，未创建外部 issue；具体人员及最终设计待确认。

- short-term workaround：固定 `invocation` accessor 的存在性检查，在定义类型化 `InvocationProperty` 后可用 `peek_service::<Accessor<InvocationProperty>>(ServiceVisibility::IncludingStaged)` 和由宿主根插件持有的一次发布表达；该有限用途已在统计中单列，不再被通用 `props` 缺口阻塞。这是已有接口的组合方案，尚未接入 DSH Rust 复刻。派发通知改用上述正式入口，无需建立另一套回调目录；本轮没有实际 DSH Rust 插件中的临时派发方案可清理。动态反射的有限组合不能扩大为任意对象反射支持。

- long-term solution：派发用途复用上述正式入口；继续按实际远程服务发现和调用方追踪用途确认服务描述目录与身份传播协议，先验证现有 SDK 组合，确有框架缺口再补接口，避免复制第二套服务或资源管理。

- 复查触发条件与下一步：派发子项已有最小场景及 Rust 回归，需求判定和接口覆盖已重算；插件负责人继续验收真实 DSH 路径。动态反射和调用方追踪由相关插件及框架负责人确认归因、取得独立替代和回归证据后再更新判定。

- 实际修复与迁移：2026-11-27 补齐 `prepare_dispatch`、快照 `emit_now` 与 `emit_now_contained`，并扩展 Rust 回归和固定 4.0.5 的双端最小场景。更新 CK08、逐 API 行为说明和 DSH 需求判定；没有声称实际 DSH 插件端到端通过。





### CORDIS-FU-006 原生热加载的构建兼容与代码保留限制

- 状态：待框架处理；已提供有限的开发用实现。

- 归因：Rust 动态类型和析构函数必须与实际编译产物一致。相同包版本不代表相同 Rust ABI；旧对象可能在插件退出后继续持有模块函数。

- 负责人：Cordis Loader/内核维护者；插件负责人应将共享类型放在契约 crate，明确原始 Arc 和全局状态的寿命。具体人员待团队确认。

- 临时方案：绑定宿主实际 Core/依赖文件；新实现使用不同构建身份；旧代码保留到进程退出，最多 64 个模块。达到限制后保留现有实例并拒绝加载。静态宿主和不匹配模块明确拒绝。

- 影响：当前不能称为任意独立二进制兼容，也不能无限换版；资源撤销不等于机器码卸载，旧副作用也不保证能回滚。

- 长期方案：可验证的构建产物清单、明确的契约升级流程，以及在保证旧对象安全的前提下改进代码回收。若采用隔离运行，应由 Loader 内部适配同一作者接口，不重新建立 Worker Plugin trait。

- 验证与关闭：以实际普通插件、错误构建拒绝、旧服务对象和换版清理验证；尚无完整安全回收方案，保持开放，不能仅因示例通过关闭。

### CORDIS-FU-005 ServiceRef 异步调用中嵌套 Lease 调用会导致进程退出

- 状态：迁移验证中；内核修复已接入共享工作区，原失败路径已通过，待最终提交及受影响回归闭合。

- 发现日期与关联需求：2026-11-27；为插件作者文档提供可运行的工具服务最小实例。

- 受影响插件与代码位置：使用 `ServiceRef::call_async` 并在回调内再次调用 `lease.call` 的插件。原路径是工具目录服务；源码涉及 `service/call.rs`、`service/lease.rs` 和 `wait_graph.rs`。

- 插件负责人：本轮插件作者文档与示例维护方；具体人员待确认。负责维护复现、推荐调用写法和修复后的回归。

- rust-cordis 负责人及其他责任方：Cordis 内核维护方；已交给并行 Loader/HMR 聊天在隔离 checkout 归因，具体人员待确认。

- 问题环境：Windows x86_64 MSVC，rust-cordis `0.2.0` 当前未提交工作区；命令为 `cargo run --locked --offline -p cordis-rs --example plugin_author --features timer,environment`。

- 应有设计与期望行为：异步服务调用在回调执行期间保留提供者；重复进入同一调用节点应安全处理，或返回明确错误，不应因等待图不变量失败终止进程。

- 归因：框架实现缺陷；外层 `call_async` 已通过 `invoke_async` 进入服务调用节点，内层 `lease.call` 再次进入相同节点，等待图将其当作必须解除但没有可解除调用边的环。尚待核对独立提供者和独立 Lease 调用的全部边界。

- 反馈状态与记录：已通过授权的跨聊天协调，向 `01a211cf-22fd-7fa1-9e50-5c8418f5bcd2` 发送复现、失败日志和上述归因；对方确认在隔离 checkout 增加复现，不修改正在生成的作者文档。

- long-term solution：明确支持或拒绝嵌套调用归因，补充同步、异步、同提供者及跨提供者组合回归，并保证不因重入触发双重 panic。

- 复查触发条件与下一步：内核修复接入后，由示例维护方在最终状态重跑原失败路径与受影响的服务、生命周期回归，更新说明后按共同关闭条件处理。

- 实际修复与迁移：内核接续聊天在 `service/bindings.rs`、`service/lease.rs` 中为每次 Lease 调用派生独立调用 pin，保留等待图的循环检查；随后串行接入共享工作区并更新源码审查。文档维护方在该源码检查点重新运行完整 `plugin_author` 示例，原来的嵌套 `lease.call` 片段也通过，严格 Clippy 通过。没有为此修改推荐示例中的直接业务调用写法。

### CORDIS-FU-004 同一 Plugin 写法的独立编译和热更新

> 适用范围：本项 2026-11-27/28 的应用宿主接入描述来自当时的开发工作区。下文 `LocalService::enable_development_plugins` 和 `--cordis-dev-dir` 是历史入口，主干 `717d0a29` 的产品进程未接入这两个入口。当前可用的源码热更新按[独立教程宿主流程](cordis-plugin-guide.md#开发目录)执行：`scripts/run_cordis_dev.py` 选择 `--package cordis-loader --example tutorial_host`，启动教程宿主。产品进程中的自动加载与管理接入仍需单独建设；原记录及开放状态保留用于后续迁移验收。

- 2026-11-28 `Fiber.entry`：新增类型化 `LoaderEntry`，在 apply 前绑定当前实例，子插件继承，嵌套控制器覆盖所属项；保存原始选项、配置来源和模块快照。弱引用避免加载项、Fiber 和控制器互相持有，启停/移动更新当前根，移除后的旧句柄不能接管同名新项。验证入口为 `fiber_entry.rs` 和真实动态宿主示例。签名包交付、状态迁移及实际 DSH 业务迁移继续由原负责人跟进，不关闭本项。

- 2026-11-27 模块与配置需求补齐：`ModuleProvider/ModuleCatalog` 提供真实导入、命名空间、来源清单、缓存、依赖/重导出图和反向失效；官方 `NativeModuleProvider` 接入普通 Rust 插件源码构建与导入。`ConfigDocument/TreeLoader` 提供原始配置、文件 include、稳定编号、冲突检测、增删改启停、文件及控制器间移动、刷新/保存和实际运行树协调；变更前准备候选，失败尝试恢复旧模块与配置。`ConfigTreePlugin` 根据声明的服务依赖重算条件和配置。固定 DSH 的上述用途已有 Rust 对应，两个子需求升级为 available；采用原生 JSON 和宿主协议，未宣称 JS/YAML 语法或 Node/浏览器内部对象一致。验证见 `loader_modules.rs`、`loader_configuration.rs`、`loader_config_tree.rs` 及真实动态宿主示例。Loader/宿主负责人维护原生实现，插件负责人迁移业务并验收；具体人员待团队确认，本轮未向外部发送反馈。

- 状态：迁移验证中；受信任本机开发路径，尚未完成正式包接入。

- 需求：新插件在宿主运行中加入、替换和卸载；一方三方都消费 `cordis-rs::Plugin`，HMR 由框架提供。

- 归因与反馈：此前 Worker SDK 建立了第二套作者接口，与用户目标不符；本聊天已确认并撤除该接口，不把固定业务 Worker 协议当作通用 Cordis API。

- 负责人：Cordis Loader/内核维护者负责加载、编译和生命周期；插件负责人负责使用同一 Plugin、登记资源和共享契约；Agent 负责人负责正式包入口。具体人员待团队确认。

- 实现：`crates/cordis/cordis-loader` 生成内部动态入口，调用原 `PreparedPlugin` 和 `LiveLoader`；`LocalService::enable_development_plugins` 接入 `--cordis-dev-dir`。普通插件示例是 `examples/plugins/cordis-plugin`。

- 2026-11-27 接口补齐：可选 loader 模块为 `Context` 提供 `loader()`，按 Realm 和代次依赖声明读取官方 LoaderPlugin 实际发布的同一个 LiveLoader；补齐保存配置、实例句柄查询及串行队列结果确认。插件负责人使用正式入口替代私下传递控制器；模块导入、内部模块图和文件配置树继续分别记录为 `Loader.module_loading` / `Loader.config_tree`，本轮没有实际 DSH Rust 插件中的临时代码可清理。原生交付和配置持久化由 Loader/宿主负责人继续处理，保持本项开放。验证见 `context_loader.rs`、`internal_status.rs` 及本轮 validation 记录。

- 临时使用方式：仅受信任本机开发；通过 `scripts/run_cordis_dev.py` 启动动态 Core 宿主，保留实际 Cargo 构建产物。详见插件开发指南。生产固定角色 Worker 流程仍独立存在。

- 剩余工作：签名包和授权接入、可携带构建产物清单、状态迁移与更完整的取消/恢复策略；原生模块图、受信任源码依赖监听及 JSON 配置持久化已补齐，实际 DSH 业务移植仍需插件负责人逐项验收。Agent 任意工具接入仍归 FU-003。

- 验证入口：Loader 的 `tests/plugin.rs` 检查普通静态宿主拒绝；`examples/native_plugin_host.rs` 通过同一源码直接挂载与真实编译换版验证服务、事件、配置、失败和清理。具体实测结果以 validation.md 为准。

- 复查与关闭：插件及宿主完成正式入口迁移、清理旧配置后，在最终提交重跑原复现与受影响回归；当前保持开放。

### CORDIS-FU-001 新签名插件不能在运行中取得宿主角色

- 状态：迁移验证中；下述已支持角色的正式路径及回归已完成，实际业务插件迁移和旧配置清理仍待对应负责人确认。

- 发现日期与关联需求：2026-11-26；全新插件包安装后，不重启服务就能绑定并启用。

- 受影响插件与代码位置：独立 Worker 与 WASI 插件；`crates/core/bootstrap/src/service/online_bindings.rs`、`online_workers.rs`、`wasi_online/binding.rs` 及调度器。

- 插件负责人：独立插件及宿主接入负责人，具体人员待确认；负责包的角色声明、适配及实际调用回归。

- rust-cordis 负责人及其他责任方：rust-cordis 维护负责人、agent-server 装配负责人，具体人员待确认。本项主要由宿主接入负责人处理。

- 问题环境：当前 0.2.0 内核与本机服务；使用经过验签的新插件 ID。

- 应有设计与期望行为：安装后保留未启用状态；操作员确认固定的包摘要、角色和配置后完成绑定，再单独确认启用。启用后新请求使用新实例，在途请求保留原实例。绑定与已选版本在重启后恢复。

- 归因：宿主接线缺失。Cordis 已有挂载、服务发布、代次及清理接口；安装包是另一种交付方式，仍需要宿主明确提供业务协议和可调用角色，不能由包名自动获得权限。

- 反馈状态与记录：已在本聊天反馈并处理；未创建外部 issue。相关框架需求 继续记录完整能力范围及余下工作，本台账不代替它的功能状态。

- short-term workaround：仅对已在启动参数中声明的 ID 使用在线换版；全新 ID 需重启装配。该方式不能满足首次接入不停服的验收条件，正式路径通过后应停止用它解释全新包的在线接入。

- long-term solution：固定摘要的持久绑定、运行中共享的管理和路由集合、动态 Worker 监督、按请求保留实例，以及沿用原升级、回滚、禁用和审计流程。WASI 和 Worker 分别检查签名角色及协议，绑定不隐式启用。

- 复查触发条件与下一步：实际插件负责人采用新流程，确认不再依靠首次装配的启动参数，并核对该插件的业务调用、失败启用、恢复和退出。任意新工具的限制另见 CORDIS-FU-003，不把它算作本流程已经支持。

- 实际迁移：已加入在线绑定、SDK/CLI/Web 入口及动态运行集合。R4 的服务端 353 项、本地服务 120 项、真实 Worker 53 项通过；其中包含首次接入、精确配置恢复、角色冲突、在途请求和进程回收。模型完整工具调用协议、状态初始化、绑定编辑或解除及跨进程 Context 接口仍按各自范围保留缺口。

### CORDIS-FU-002 缺少通用的配置、属性访问和提交前控制

- 状态：待框架处理。

- 发现日期与关联需求：2026-11-26；完整底座对齐，关联 相关框架需求 及 TS `internal/config`、`internal/get`、`internal/set`、DSH `internal/commit`。

- 受影响插件与代码位置：需要改变配置处理、拦截属性访问或参与提交的插件；具体业务插件待登记。现有实现见 `crates/cordis/cordis-rs/src/sdk/validation.rs`、`sdk/reflection.rs`、`observation.rs` 和更新流程。

- 插件负责人：需要这些能力的插件维护负责人，具体人员待确认；在接入前补充实际插件的复现及边界。

- rust-cordis 负责人及其他责任方：rust-cordis 核心和 SDK 维护负责人，具体人员待确认。

- 问题环境：当前 0.2.0；事件发送和监听注册已有控制接口，本项不把它们重复算作缺失。

- 应有设计与期望行为：插件可在明确阶段检查、转换或拒绝其他相关操作；回调运行时能确认操作方、原值、候选值及修订号，退出后不能继续控制新操作。

- 实际行为、最小复现和证据：`ConfigSchema` 只检查交给它的配置，`Accessor` 只控制它声明的属性；只读 Observation 不能改变或拒绝正在处理的操作。当前没有统一公开入口覆盖上述四类控制。API 矩阵保留为 ❌，不能用事后观察代替。

- 归因：框架或 SDK 能力缺失；不是只有 TS 事件名没有照抄。缺少的是在对应阶段执行控制的用途。

- 反馈状态与记录：已在本聊天和 相关框架需求 中反馈；尚未创建外部 issue，也尚未指定具体人员。

- short-term workaround：插件在自己拥有的配置入口使用 `ConfigSchema`，在自己的服务和属性方法中显式检查，并通过现有更新结果处理拒绝或未知提交结果。范围仅限这些入口，不能声称已经拦截全部其他插件；也不能复制第二套资源和依赖管理。

- long-term solution：先定义 Rust 类型化的阶段、输入和返回结果，再提供由 PluginRunContext 管理的控制注册。配置、服务值和权限边界不能被类型擦除回调绕过；回调在释放内部锁后执行，退出等待已开始的回调。验证转换、拒绝、panic、顺序、竞争修订、卸载及递归等待。

- 复查触发条件与下一步：核心负责人确认各阶段协议与兼容边界后实现；插件负责人用原复现验证并替换临时入口，完成回归和清理。

- 实际迁移：尚未实现统一控制接口；没有新增通过证据。

### CORDIS-FU-003 Agent 工具协议不能接入任意新工具

- 状态：待框架处理；本项由 Agent 工具协议及宿主负责人处理，不归为 Cordis 内核缺少工具方法。

- 发现日期与关联需求：2026-11-26；新业务插件能在运行中加入，不限于现有示例操作，关联 相关框架需求。

- 受影响插件与代码位置：具有新名称、参数结构或结果结构的工具插件，例如 grep。`crates/core/contracts/core-contracts/src/model.rs` 的 `TextOperation` 仅包含 Uppercase、CountCharacters、SaveArtifact，`TextToolCall` 的业务输入只有 text；模型工具描述、解析和 Worker/WASI 适配仍按这些操作选择。

- 插件负责人：工具插件维护负责人，具体人员待确认。

- rust-cordis 负责人及其他责任方：Agent Loop、工具契约和 agent-server 接入负责人，具体人员待确认；rust-cordis 维护负责人确认服务、事件和资源生命周期的使用方式。

- 问题环境：当前进程内 Cordis 可发布任意已编译的 Rust 服务类型。`crates/core/plugins/tools-and-extensions/tool-execution/src/lib.rs` 的 `ToolCatalog` 已能保存任意名称、schema 字符串及字符串处理函数；它尚未贯通当前模型工具发现和 Agent 调用链，也没有形成可由独立包使用的完整工具协议，不能算作完全没有目录实现。

- 应有设计与期望行为：安装一个声明了新工具名称及参数结构的包后，可通过确认绑定、启用，让模型发现它并调用；输入校验、权限、审批、版本固定和退出收束仍生效。

- 实际行为、最小复现和证据：当前绑定 `operations:["grep"]` 会被拒绝，`TextToolCall` 也无法表达 grep 的独立参数结构。已有 uppercase/count_characters 的接入测试不能证明这项能力已经提供。

- 归因：Agent 工具契约和宿主接入缺失；不是缺少 `ctx.plugin`、`ctx.on` 或类型化服务发布，也不能通过增加一个无实际调用链的 Cordis 方法解决。

- 反馈状态与记录：已在本聊天明确反馈，加入 相关框架需求；尚未创建外部 issue，具体负责人待确认。

- short-term workaround：宿主为确实需要的工具显式增加描述、参数检查、权限和调用入口，再部署该版本；这需要重新编译，不能满足新工具不停服接入。也可先在插件内部完成业务服务，由明确的 Rust 调用方消费。禁止把新工具伪装成 uppercase 等旧操作，避免绕过原权限和审批含义。

- long-term solution：先审查并扩展已有 ToolCatalog，将共享的端口和数据放入 Agent 契约，提供可在运行中登记和撤销的工具描述及实例，由统一服务管理名称、参数/结果结构、权限及运行代次。模型发现、调用解析、工具派发、审批和持久配置必须使用同一份描述及实例快照；Worker/WASI 根据明确的通用协议接入。业务类型和 JSON 边界留在 Agent 契约与适配层，Cordis 内核继续只负责服务、事件、依赖和资源归属，不平行再造一个无消费者的目录。

- 复查触发条件与下一步：先确定开放工具契约，再从模型发现到真实 Worker/WASI 调用实现一个全新名称的工具；验证错误参数、权限拒绝、竞争启用、旧请求、恢复和卸载，不以登记成功代替业务执行。

- 实际迁移：尚未实现开放工具契约；现有角色的首次在线接入只解决其自身范围。

### CORDIS-FU-008 Pending Fiber 的稳定 effect 所有权与注册活性

- 状态：已修复并关闭；2026-11-27 最终合成源码及 DSH 受影响同例已复验。
- 发现日期与关联需求：2026-11-27；LSP、browser、computer 注册表的 TS caller-owned effect 语义，关联 CK03。
- 归因：Core 只有运行代次绑定的 defer/group/adopt；旧 RunContext 在 Pending 或重应用后不能表达稳定 Fiber 的新 effect 所有权，不是 Rust 语言限制。
- 插件负责人：本次 DSH Rust 注册表维护方；框架负责人：本次 Cordis Core 维护方。
- 原复现：source 失去发布后 consumer 进入 Pending；固定 TS 允许旧缓存 registry 新增 caller-owned effect，该 effect 跨恢复 apply 存活，下次卸载或最终 dispose 才清。Native defer/group/adopt 原先均拒绝。
- 实际修复：Core FiberEffectScope 维护独立稳定 effect 轮次，复用既有 Generation/EffectHandle 清理机制；Pending 恢复保留轮次，正常卸载封闸并清理轮换，最终停止与 DriverDrop 仍交付清理。旧运行代次的服务、发布、任务权限继续失效。
- 活性：EffectHandle.is_active 在自身 cleanup 被领取或 owner/祖先组封闸时同步失活；is_disposed 保持完成态含义。DSH Lease 保存该 token，LSP/browser/computer 注册槽不再用旧 caller generation 判断存活。
- 临时方案清理：LSP 取消强 Binding 策略及旧 generation 拒绝注册的补丁，改用真实 Core scope；不在 host 监听状态后另造生命周期驱动。
- 验证：crates/cordis/cordis-rs/tests/fiber_effect_scope.rs 六项 Native 覆盖 Pending/恢复/再失依赖、嵌套、并发 stop、异步清理与取消等待、错误/panic 报告、DriverDrop、同步失活及清理重入拒绝。DSH 固定 TS 真实同例、blocked-cleanup 路由复用和四项嵌套 effect 转换矩阵已通过；最终广回归结果见本次交付记录。


### CORDIS-FU-009 会话批次通知的显式预准入

- 状态：已修复并关闭；2026-11-27 当前合成源码通过 Core 全特性 377 项 Rust 测试、7 个 trybuild 夹具、严格 Clippy、API 生成页 --check 和格式/布局检查，DSH Actor 38 个真实 TS 可比较项无差异。证据见本批 core-summary；该关闭只对应本条通知预准入缺口。
- 发现日期与关联需求：2026-11-27；DSH Session.append 的通知批次快照与 once 行为，关联 CK08。
- 插件负责人：本次 DSH Session/Host 维护方；框架负责人：本次 Cordis Core 维护方。
- 原复现：真实固定 TS 在提交前收集整个批次的 bound callbacks。第一成员撤销 late listener，已收集的后续成员仍调用；同批两个成员捕获同一个 once wrapper，均调用。第二成员发送检查拒绝时，整批无状态修改和通知，下次 append 仍可调用 once。
- 归因：prepare_dispatch 只选快照，不取得回调执行权；发布时重新 claim 会跳过被撤销项。Host 后置 enabled 标志亦会错误跳过已捕获项。这是 Core 原语与 Host 适配缺口，不是 Rust 语言无法表达。
- 实际修复：新增线性 AdmittedEmit，由 EventDispatch.admit_emit_now 持有真实 CallbackClaim 与回调；准备不消费 once，Drop 放弃释放 claim。发布才消费 once，先前已准入的成员均执行；普通 emit/query/waterfall 的撤销规则不变。挂起异步回调继续持有执行权，owner 退出仍等待排空。ListenerContext.is_pre_admitted 让 Host 仅对这个显式路径保留捕获语义。
- 临时方案清理：DSH PreparedEmit 使用原生预准入对象，移除发布时重新检查活性的路径；不在 Host 建立另一套回调调度器。业务先准备全部成员，再提交全部状态，最后逐成员发布。
- 生命周期边界：预准入对象用于短时同步事务；持有时等待对应 owner 卸载会等待自身，业务必须先发布或释放。多个业务批次的状态隔离仍属于 Session 合同；新 API 不承诺任意 JS callback 数组同构。
- 验证：tests/admitted_notifications.rs 覆盖同批 once/显式撤销、失败准备不消费 once、Drop 放行真实退休屏障、owner 关闭后发布、真实异步前沿/尾部及排空、普通派发不变与嵌套 preflight。旧 prepared_dispatch/once_cleanup 仍保留回归。正式 API 按 AGENTS 逐方法审查并生成 HTML；最终日志、源码指纹及实际 DSH TS 同例结论由本批验收记录给出。

- CORDIS-FU-009 关闭补充：显式 Lease.dispose 同步发出 native request_dispose；每个监听绑定 WeakEffectHandle，原生 claim 统一按 Effect.cleanup→occurrence admission 锁序登记。清理尚未轮询时，新普通调用和新预准入立即拒绝；此前已准入项仍执行并维持 owner 排空。Native 7 项与其余受影响准备/once/policy 28 项全部通过，Host 4 项通过，真实 Actor 38 个可比较项无差异。初轮全特性失败是旧 all-event-policy 夹具误阻塞 owner 的 Active internal/status 通知；修正为仅阻塞 Ping，仍计数 Text 验证退休后不调用，未增大 timeout。最终全特性 Rust 计数与 7 个 trybuild 夹具、当前源指纹、严格 Clippy/API/layout/format 日志以相邻 dsh-rust-cordis/evidence/batch2/core-summary.json 为准；旧失败日志原样保留。



### CORDIS-FU-010 插件原语入口与内部生命周期机制的边界收敛

- 2026-11-29 控制契约继续对齐：effect 的单个 disposer、同步迭代和异步流统一进入收集/失败回滚/逆序清理执行器；异步迭代关闭等待在途 next 并收回其最后产出，组可 ready 或直接 await。登记检查新增未知事件 wrap/wrap_async 与 takeover，支持按原 owner 转注册其他事件，短路默认登记和后续检查；同事件递归仍拒绝。服务 InternalGet/InternalSet 使用普通 on 登记同步 next 控制链，支持替代受保护的读取结果、候选值改写和写入否决；既有 get/lease/service_snapshot/set 已接入。属性 Accessor 和根宿主/反射目录读取保持独立。最终 Core 469 项与 7 个编译夹具、固定 TS 91 项、17 个新原复现、严格 Clippy、作者/教程和原生 HMR 通过；42 项文档/证据回归及生成检查通过，143 个检查点未漂移，详情见 validation.md；不宣称任意 JS Proxy 或全部 DSH 控制事件已兼容。DSH 存储层未在本轮修改。

- 状态：首轮收敛及迁移验证完成；常用作者原语、内部准入封装及 Core/DSH Host/Session 合成源码回归已通过。剩余所列差异继续跟踪，未以本轮验收宣称完整 TS 对等。公开接口与行为边界见统一 API 文档，本条不重计兼容率。
- 受影响插件与代码位置：Core 的 lib.rs、event.rs、event/dispatch.rs、context.rs、resources/listeners.rs、sdk/effects.rs、compat/v4.rs；官方 cordis-loader；相邻 dsh-rust-cordis 的 rust-dsh-host/pipeline.rs、events.rs 和 lib.rs，以及其 Session/Agent 调用方。
- 插件负责人：DSH Host/Session 与官方插件示例维护方；具体人员待团队确认。
- rust-cordis 负责人及其他责任方：Core 事件、资源与 SDK 维护方共同负责公共契约；Loader 维护方负责高级管理入口和迁移；具体人员待团队确认。
- 问题环境：当前工作区 cordis-rs 0.2.0；对照 @deepseek-ai/cordis@4.0.5 与固定 DSH 提交 4b399c39a6d1479cd84ca591b4d7c88e24d38a96，分别记录版本差异。
- 应有设计与期望行为：作者以 on/once/emit/parallel/serial/bail/waterfall/effect/plugin/inject 表达常用操作，签名符合 Rust；框架自动负责已接收调用的所有权和排空。Session 的批次提交与逐监听错误处理保持业务归属。
- 改动前的最小复现与证据：Core emit 顺序等待 observer，TS emit 则只执行同步前沿；同一 Rust 事件的 observer 在 query 中被跳过、responder 在 emit 中被跳过，而 TS 的普通监听列表由派发方式解释。dispatch 选监听后才运行发送检查，prepare_dispatch 才是先检查再选监听的路径。AdmittedEmit/admit_emit_now/is_pre_admitted 经 crate 根公开，后者及准入类型还出现在作者生成页。常用 plugin/inject/serial/bail 名称目前只由不完整的 compat::v4 Context 提供。DSH Host 又公开 observe/around/mount/cleanup 等入口，存在作者模型分叉。
- 归因：框架公共接口与宿主适配的设计问题；类型化事件、Arc、Future 的表达差异不能解释命名、角色筛选、快照活性、启动期暂存或错误结果的不同。事件、effect、更新控制的部分契约仍未实现，另有需要明确选择的原生语义。
- 反馈状态与记录：已在本次审视及现有审查文档反馈，未创建远端 issue。FU-008/FU-009 的已测行为修复继续有效，本条跟踪作者接口与封装，不将它们重新标成未实现。
- short-term workaround：普通作者使用统一原语；Session 用短时 dispatch 先捕获、提交后通知。内部调用保留已封装，旧兼容入口仅转发；未覆盖能力使用以下明确的 workaround。保留 once、撤销和 owner 排空回归。
- long-term solution：在同一个 Plugin/PluginRunContext 上收敛作者入口，先确定统一回调契约，不能仅为分角色派发增加别名。提供清楚的快照阶段契约并封装准入协调；effect 自动选择正确 owner，普通服务调用自动管理调用期间的资源保留。区分宿主管理、高级扩展和普通作者 API；迁移调用方后再退役旧入口，不保留第二套永久 SDK。所有差异单独归为语言表达、未实现或主动语义改变。
- 复查触发条件与下一步：事件/SDK 公共契约调整或 DSH Host 升级时，由上述负责人复查。验收必须覆盖相同监听的不同派发方式、同步与异步前沿、false/0/空字符串、scope/prepend/once、快照前后撤销、批次失败不提交、Pending effect、嵌套采集、子插件清理、启动错误和服务在途调用。
- 实际修复与迁移：2026-11-28 在原 Context/PluginRunContext 提供 on/once/emit/parallel/serial/bail/waterfall/effect/plugin/inject 入口及 get/provide/extend/isolate/intercept；同一普通监听参与多种派发，旧顺序通知明确改名 notify_serial。dispatch 先检查再绑定，撤除公开 AdmittedEmit/admit_emit_now/is_pre_admitted。ready 对启动失败返回 ActivationFailed，管理端 settle 保留失败快照。parallel/serial/waterfall/plugin/inject/effect_async 在调用时即由框架启动，放弃等待不取消已开始工作；serial 对同步回调也保留 await 边界。effect_async 的退出等待清理交付。DSH 的 Host、Session 与直接测试已迁移，其他业务调用经隐藏转发使用同一 Core；类型化事件经 ctx.event::<E>() 选择后使用相同原语名，以兼容已有字符串事件接口。
- 阶段验收与关闭边界：最终 Core all-features 423 项、7 个编译契约夹具，固定 TS 4.0.5 双端 74 项及源码一致性校验，DSH Host/Session 22 项相关回归均通过；严格 Core Clippy、官方 Loader 全目标编译、作者示例及教程 6 章、API/能力生成检查通过。原快照、once、撤销、排空、失败批次与 Pending effect 复现均保留。未重测历史性能，额外整工作区编译受 Wasmtime/MSVC D8050 阻断。所列 owned next、异步 bail、迭代形态及主动语义差异继续开放；该阶段证据不是全量 TS 或 DSH E2E 对等判定。

- 固定 TS 复查修正：TS effect 只采集返回或产出的 disposer，并不自动采集 setup 内其他登记；当前实现按此规则处理。迭代/异步流用明确资源组或组合 disposer 表达，不把自动嵌套登记作为 TS 对等要求。
- 已发现并补偿的边界：定向发送检查先做接收者谓词再消费 once，回调前同步撤销，错误或重入都不复活；相应固定 TS scoped-dispatch 对照保留。串行/waterfall 对未执行的已捕获回调加入真实等待关系，遇到回调等待后续 owner 退出的环时明确拒绝，workaround 是在回调中请求停止、在派发外等待完成。
- 后续能力补齐：异步 bail 已用 BailResult 的值/Promise 联合返回实现，遇到 Promise 即停止扫描；EventNext 改为 owned，run 调用即开始、丢弃等待不取消，共享剩余游标并可重复执行 terminal。框架 await 的反应时序由每 Runtime FIFO 队列补齐，插件 apply 自动纳入；DSH Host Next.run_checked 同步转发启动并保留结构化错误。最终 Core 438 项、7 个编译夹具、严格 Clippy 和固定 TS 83 项双端及源码守卫通过；作者示例、教程 6 章、官方 Loader 全目标与 API/能力文档 40 项回归通过，见 validation.md。SDK await_future/yield_now 作为源码级语言适配，普通 Rust await 的语义不被暗中改变。apply 的原生取消规则仍是主动语义选择，已单列，未当作 JS Promise 可取消的等价证明。
- 尚需保留的 workaround：Iterator/Stream 通过明确组合清理；任意用户 Future 内部 Ready await 依赖的 JS 时序需在源码位置改用 SDK await_future，空边界使用 yield_now；Tokio yield 不保证严格交错顺序，完全透明模拟则需源码转换。外部 Tokio 任务不自动纳入框架队列。短时单次快照和保存的 next 保留未调用 owner，不能同时等待该 owner 退出。DSH 单次 terminal 策略留在适配层，Core 默认按 TS 4.0.5 共享游标。差异分别归因，不用 Rust 语言原因统称。

- 2026-11-29 二次收敛：真实移除旧同义入口和 compat Context，统一默认参数及入门 FunctionPlugin；独立 Root inject 保留在原生 Context。双 Dispatch 共用调用核心，内部 callback 执行形态八种归一为四种；Loader 共用准备/安装，原高级能力及策略不变。现有调用、例子与断言同步迁移。Core 450 项与 7 个编译夹具、固定 TS 83 项、DSH 88 项、文档 44 项通过，详情与最终场景状态见 validation.md。源码仍未提交，本条不冒记为已完成最终提交验收；所列语言适配与真实差异继续保留。


### CORDIS-FU-011 撤销后的检查仍被旧快照误判为递归

- 状态：已关闭。最终源码状态已通过全特性、原复现和受影响 DSH 回归。
- 发现日期：2026-11-28；关联 CK08，来自 DSH scoped dispatch 一次性检查的真实 TS 复现。
- 插件负责人：本次 DSH Host 维护方；框架负责人：本次 Core 事件维护方。
- 原复现：检查先注销自己，再同步发送同一事件。实际 Cordis4.0.5 的显式目标过滤加 disposer 组合正常完成；Rust 旧 RawListener 在检查活性前先检查 is_invoking，因尚未物理移除的旧条目错误拒绝嵌套发送。发送和监听注册的 typed/any 检查共用此错误顺序。
- 修复：先 claim；已撤销、已退休或 once 已消费时直接跳过，再对仍有资格执行的检查判断递归。无新增公开 API，不改变有效递归检查的保护、原子注册或 owner 清理。
- 临时方案清理：DSH 的 once 资格在事件名和业务目标过滤之后消费，并同步请求原生撤销；无需为了绕开递归检查另建原生注册槽。
- 验证：新增 revoked_checks.rs 四项，分别覆盖 typed/any 发送及注册检查，每项包含显式撤销与 once 消费；原 any_dispatch_policy/listener_policy 中有效递归保护仍通过。DSH targeted_once_checks_match_explicit_real_ts_composition 现场运行真实 Cordis4.0.5，比较选择、抛错后消费与注销后重入。
- API 边界：原 TS internal/dispatch 本身广播，不自动按业务 carrier 过滤。Rust on_dispatch<E> 的目标过滤属于显式组合辅助接口；不能把原生 meta 广播记成 TS 缺陷。FU-010 的完整插件作者 API 收敛仍独立待处理。

- 最终验收：Core 381 项 Rust 测试及 7 个 trybuild 用例通过，严格 Clippy、格式、API/能力生成检查和测试布局通过；DSH 78 项测试及具名事件33组、目标检查3组真实TS组合通过，旧287项保留原2项Prompt差异。第二/三批回归同时通过；源码与日志指纹见 当前 Core 回执（外部应用工作记录，不随本框架 MR 提交） 和 DSH 第四批回执（外部应用工作记录，不随本框架 MR 提交）。本批没有新增 Core 公开 API，FU010仍独立待处理。


### CORDIS-FU-012 受管资源计量的稳定元数据与准入释放契约

- 状态：需求待归因与接口评估；静态核查已完成，最小运行验证和 API 设计尚未实施，不记为已复现的内核实现缺陷。
- 发现日期与关联需求：2026-11-28；Resource Manager 设计（外部应用工作记录，不随本框架 MR 提交）中的通用任务、监听、服务及资源归属计量；Core 协作（外部应用工作记录，不随本框架 MR 提交）进一步区分现成能力与待评估接口。
- 受影响插件与代码位置：拟议 `agent-resource-manager`；Core 的 `effect.rs`、`observation.rs`、`resources/tasks.rs`、`resources/listeners.rs`、`service/call.rs` 与 `execution.rs`。
- 插件负责人：Resource Manager、Wasm/Worker Host 与能力网关维护方，具体人员待认领。框架负责人：Cordis 资源、Service 与生命周期维护方，具体人员待认领。
- 现有能力与静态证据：`FiberSnapshot` 可读实例和当前代次；`EffectMeta` 仅有 label/children；ObservationHub 异步记录不包含全量资源类别、精确 owner/generation 及执行耗时。事件 policy 可拒绝指定路径的操作，但检查通过后实际提交仍可失败，单靠检查加计数、异步通知减计数不能形成正确的硬配额账本。内部执行 owner 栈不是公开契约。
- 应有行为：如业务确需覆盖任意框架受管对象，计量在真实注册/提交、转移和完成释放处保持同一身份与租约；失败、并发、取消、Pending、热更新和 owned child 转移不遗漏或重复归还。此需求不包括拦截任意原生 allocator/FFI/线程。
- 最小验证场景（待执行）：并发注册两个资源且第二个在 policy 通过后提交失败；旧代次在途调用与新代次同时运行；owner 转移后原 owner 退出；取消等待早于资源实际回收。分别核对准入、实际存活、归属及最终额度，无虚假释放。
- 归因边界：宿主自有入口的预算、包映射、Host/进程采样和 20 MB 常态回收属于插件/应用责任，首版不需要等待内核。任意已保存 Context/监听/lease 的绑定身份、通用受管资源稳定元数据和提交/释放配额扩展属于窄框架需求候选，需由上述最小场景确认。FU-007/FU-010 已覆盖的调用方追踪与作者接口收敛继续复用，不另造生命周期；FU-008/FU-009 的已修复行为保持关闭。
- 反馈状态与记录：已记录本次设计与本台账；尚未向远端创建 issue 或发送消息，待负责人按最小场景确认后反馈。
- short-term workaround：在可信 Tool/Model/Storage/Edge、Wasm 和 Worker 入口绑定精确身份并同步预留 RAII 租约，租约随实际工作对象释放；仅声明覆盖这些接入点。Observation 用作变更提示与快照对账，不作准入或释放事实来源。
- long-term solution：优先复用既有运行代次与 Effect/Service 所有权；评估最小只读资源类型、ID、owner、scope kind 和绑定代次契约，必要时再增加 opt-in 的注册提交/转移/清理准入票据。规则与资源计费单位留在 Resource Manager，不将 MB、Token、包权限和 OS 配额写入 Cordis 内核。
- 复查触发与替换条件：MVP 证明需要通用覆盖，或 Core 资源/Service/作者契约收敛时，由双方复核；正式契约接入后移除对应宿主临时映射或包装，在最终实现状态重跑原场景、插件生命周期及受影响回归，并更新 API 审查与生成页。

### CORDIS-FU-013 DSH 异步初始化期间的事件可见性

- 状态：生产修复和内核/宿主回归已完成；DSH 第十批应用验收独立记录。
- 需求与归因：time-context 在注册 timeContext 投影后立即安装 prepended pre-step，再等待注册 Promise。真实 TS ready/cancelled/disposed/failed 同例证明等待期间监听必须可见；旧 native 事务发布会使外部请求绕过该监听。属于框架缺少 TS 发布时机选择，不是插件 scope 问题。
- 插件负责人：本批 Rust DSH time-context / Host 维护方；框架负责人：本批 Cordis 事件资源维护方。已本地记录，无远端消息或 issue。
- 修复：Core publish_events 只选择后续事件注册的公开时机；DSH Host 自动选择。保留 native 默认事务发布、服务提交、原 owner/generation/effect、once 与清理屏障。Host 同步请求加载中 fiber 的取消，再等待实际清理；只读目录反射保持缓存服务读取，资源登记仍受生命周期控制。
- 临时方案清理：没有通过把监听放到额外 Runtime、父级 scope 或提前宣布插件初始化成功绕过问题。
- 证据：Core live_events 两例、原 prepared_dispatch/staged_events、整个 Core79目标/452项及7编译夹具、严格Clippy、固定4.0.5原语83例；DSH time-context/shell-env133例及4.0.5可直接运行的126例，原DSH vendor4.2缓存源码不兼容4.0.5的7例单列。最终应用指纹、浏览器和会话保留见 ../../dsh-rust-cordis/evidence/batch10/summary.json；该文件完成前不代表应用验收完成。

### CORDIS-FU-014 插件启动依赖图预检与 Pending 根因诊断

- 状态：设计待实现；已核对当前内核保护并执行双方必需依赖的最小验证。新增诊断能力尚未交付。
- 发现日期与需求：2026-11-29；Plugin 依赖解析（外部应用工作记录，不随本框架 MR 提交）的静态依赖检测、运行诊断与治理评审。
- 受影响插件与位置：宿主装配/插件管理、Loader、诊断工具；`cordis-rs/src/plugin.rs`、`service/store.rs`、`service/index.rs`、`lifecycle/handle.rs` 和 `wait_graph.rs`。
- 插件负责人：CodeAgent 装配与插件管理维护方，具体人员待认领；框架负责人：Cordis Service/生命周期与官方 Loader 维护方，具体人员待认领。
- 归因：增量设计覆盖跨内核和宿主的诊断缺口。现有服务发布预检会拒绝已公开/候选提供方形成的依赖环，包含可选依赖；执行等待图保护实际调用与退出等待。它们没有完整计划的提供项元数据，也不能单独解释未执行 apply 的 Pending 闭环。当前 Plugin 声明 inject，无统一 provides；现有公开快照尚未给出同一修订下完整的绑定图。
- short-term workaround：受控宿主按装配配置记录预期提供项，结合 state、inject、service_inventory 与错误报告人工诊断；等待带产品明确的窗口。未知/动态提供项保持不确定，不全局拒绝。修复业务依赖方向；禁止自动删除必需依赖或用裸对象绕过租约。
- long-term solution：冻结计划的提供项/依赖元数据，按精确类型和 realm 构建启动图与寿命图；先求可推进集合，再对剩余图求强连通分量；未知条件单列。评估最小只读绑定图与修订契约，诊断器在锁外分析并重查修订；宿主管理方承担超时、回滚和降级策略，可观测负责呈现。
- 反馈状态：已记入本地设计与本台账；未发送外部消息或创建远端 issue。
- 复查与关闭：实现方案通过评审、图事实接口或 Loader 计划变更时由双方复查。最终提交状态下重跑两/三节点环、自环、可选环、缺提供方、外部可行提供方、条件声明、realm 错配、重载、取消、治理回滚及修订竞争；移除被正式元数据替代的宿主临时映射。完成前保持未关闭。

### CORDIS-FU-015 受管子插件 replace_instance 的后继所有权

- 状态：当前行为已最小复现；框架契约和修复待评审、待实现，未关闭。
- 发现日期与需求：2026-11-29；Plugin 子插件归属（外部应用工作记录，不随本框架 MR 提交）要求替换后的子实例继续由父插件清理。
- 受影响插件与位置：需要切换子模块实现的装配插件；`cordis-rs/src/lifecycle/handle.rs::replace_instance`、`resources/owned/transfer.rs::register_owned_child` 及官方 Loader。
- 插件负责人：采用子模块替换的装配插件维护方，具体人员待认领；框架负责人：Cordis owned child/生命周期维护方，具体人员待认领。
- 归因：受管替换的框架组合契约缺口。父级清理闭包持有原子实例句柄，replace_instance 通过旧 Context 创建后继，未转交父级 owned child 登记。Context 来源不能单独证明后继所有权。当前只能承诺独立实例后继语义，不能把它描述成完整受管子插件替换。
- short-term workaround：同实例用 update/restart；集合由父级 owned LiveLoader 管理；单 Service 连续切换用 owned ServiceSlot。普通先停后换先准备配置，等待旧实例退出并检查清理结果，再用仍有效的父 PluginRunContext mount 新实例；由控制器串行处理并检查启动结果，允许不可用窗口，新启动失败无自动恢复承诺。
- long-term solution：优先在已有 owned child/Loader 上收敛父级受管替换操作。确保新旧候选始终可由父级关闭收回；明确准备失败、启动失败、不可用窗口、修订竞争、取消与已接收操作的结果；不扩展为自动内存迁移或多服务事务。
- 反馈状态：已记录本地复现、设计和台账；未创建远端 issue 或发送消息。
- 复查与关闭：正式契约接入后，由插件负责人替换对应组合方案，清理临时补偿；最终提交状态重跑父级替换后退出、替换失败、父级并发关闭、调用方取消、在途调用和连续替换，确认后继归属与最终资源清理。同步 API 行为审查、模块导读及生成检查后关闭。

### CORDIS-FU-016 共享事件契约的名称治理与生成登记

- 状态：工程治理需求待实现；运行时名称冲突检查已有，本项不将其记为缺陷。
- 发现日期与需求：2026-11-29；Event 登记实现（外部应用工作记录，不随本框架 MR 提交）的名称规则、归属和项目级事件目录。
- 受影响插件与位置：共享事件的业务插件和第三方接入；`cordis-rs/src/event/store.rs`、`event.rs`、`crates/core/contracts/` 与 `scripts/cordis_api_audit/`。
- 插件负责人：各领域契约维护方及第三方接入维护方，具体人员待认领；框架负责人：Cordis 事件维护方；工具负责人：API/契约生成与 CI 维护方，具体人员待认领。
- 归因：共享契约治理属于工程/领域责任；当前内核已有空名称与类型冲突兜底。项目格式、前缀归属、完整定义目录及静态 CI 查重尚无本节设计要求的统一交付。
- short-term workaround：跨插件从同一契约 crate 导入 Event，评审检查名称与 Args/Output，运行时保留现有校验；现有名称渐进评估，不做无依据批量改名。跨 Runtime 名称一致性由共享契约保证。
- long-term solution：复用 AST/API 审查生成链路提取实际定义及显式外部/宏元数据，关联领域、负责人角色、模式、路由、版本和源码；CI 检查同名多类型、前缀、缺失归属和生成漂移。统一 API 入口继续为 docs/rust-cordis-api/index.html，避免新增手工维护的平行接口清单。是否新增内核独立事件声明 API 需按实际用例另行评审，当前方案不依赖它。
- 反馈状态：已记录本地设计和台账，无外部消息或远端 issue。
- 复查与关闭：工具方案落地后，领域负责人迁移共享定义并清理临时清单；最终提交状态验证静态重名/非法名、同类型多监听、同批次冲突、跨 Namespace 冲突、未加载事件、宏/外部输入、既有 internal 前缀及热加载契约版本，同时重跑受影响运行时回归；记录证据后关闭。

### CORDIS-FU-017 配置 next 与普通 TS waterfall 的续链边界

- 状态：待框架处理；本轮 API 收敛不改变既有配置续链行为。
- 发现与归因：2026-11-30 完整 API 审查发现，`ConfigNext` 使用弱引用、同线程和一次消费约束；固定 TS 4.0.5 的普通 waterfall 使用共享回调游标，队列耗尽后可重复调用 terminal。该边界来自当前配置解析设计，不能归因于 Rust 必然限制，也不能通过把所有 next 合为一次性句柄来精简。
- 位置与责任：`crates/cordis/cordis-rs/src/configuration.rs`，回归 `tests/config_protocol.rs`；框架负责人为 Cordis 配置与事件维护方，具体人员待认领；插件负责人为依赖配置中间件的业务维护方，具体人员待认领。现有审查证据为固定版本源码对照与单次/跨线程/失效回归，重复配置 next 的真实 TS 同例尚待补充。
- 有边界的临时方案：配置中间件在同步回调中推进 next 一次；需要重复调用、保存或异步处理的业务流程使用普通 waterfall，不能宣称两者具有相同续链语义。
- 后续与关闭条件：补充真实 TS 配置续链同例，检查重复 terminal、保存 next、解析递归、预览资源、失败回滚与目标退出；实现共享续链后由插件负责人替换临时限制，清理过时断言，并在最终提交状态重跑同例及原配置/事件回归。反馈目前限本地审查与台账，未创建远端问题。
