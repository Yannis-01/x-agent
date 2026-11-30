"""Join an explicit implementation review to every public Rust AST record.

Unknown methods fail closed. Data declarations are recorded separately from
behavioral APIs, and a test reference never implies TS differential coverage.
"""
import argparse
from copy import deepcopy
import hashlib
import json
import pathlib
import tomllib
from doc_language import plain_chinese
from artifact_paths import intermediate_directory

DEFAULT_ROOT = pathlib.Path(__file__).resolve().parents[2]
ROOT = DEFAULT_ROOT

# Manual review input, not a generated report. No command auto-updates this value.
# Inspect the implementation and affected regressions before changing it.
REVIEWED_NATIVE_SOURCE_TREE = "8546bace07f9a63f52188ec26211f9f3f0360cfa1045ddd500fbd2dcdb9f815d"


def native_source_tree(root: pathlib.Path) -> str:
    entries = []
    for path in sorted((root/'crates/cordis/cordis-rs/src').rglob('*.rs')):
        name = path.relative_to(root).as_posix()
        digest = hashlib.sha256(path.read_text(encoding='utf-8').encode()).hexdigest()
        entries.append(name+'\0'+digest+'\n')
    return hashlib.sha256(''.join(entries).encode()).hexdigest()


def check_reviewed_sources(root: pathlib.Path) -> None:
    if native_source_tree(root) != REVIEWED_NATIVE_SOURCE_TREE:
        raise ValueError('Native source changed; inspect the implementation and affected regressions '
                         'before updating REVIEWED_NATIVE_SOURCE_TREE in build_native_review.py')


rules = {}


def review(ids, notes, tests='', gap=''):
    for identity in ids.split('|'):
        assert identity not in rules, identity
        paths = ['crates/cordis/cordis-rs/tests/'+path for path in tests.split('|') if path]
        for path in paths:
            assert (ROOT/path).is_file(), path
        rules[identity] = dict(notes=plain_chinese(notes), verification=paths, remaining_gap=plain_chinese(gap))

# One explicit review per current behavior API.
review('PluginRunContext::publish_events',
       '普通 plugin 在业务 apply 前自动选用，普通监听和 typed/any 检查在注册调用时公开；服务仍待 apply 成功提交。显式 PreparedPlugin 装配默认保留事务发布，高级宿主可主动选用此规则。公开监听保留同一 generation、once、scope、取消与清理责任；apply 失败或 owner 卸载撤销，不创建旁路 Runtime。',
       'live_events.rs|prepared_dispatch.rs|staged_events.rs', '这是框架内部的发布协调入口，TS 没有同名方法。普通 plugin 由 Core 自动选用；显式候选宿主按需选择，普通插件作者无需调用。')

review('FiberHandle::effect_scope|PluginRunContext::effect_scope',
       '保留稳定 Fiber 的自定义 effect 所有权，不固定到旧一次运行。Pending 可登记清理，依赖恢复重应用时保留；下一次卸载或最终停止时清理。旧运行 Context 的服务、发布和任务权限不会复活。',
       'fiber_effect_scope.rs', '')

review('FiberEffectScope::defer',
       '稳定效果域共用 epoch 准入解析，仍不恢复已退休运行上下文的服务、任务或发布权限。在当前 Fiber effect 轮次登记一次异步清理。停止和登记通过 admission gate 决定归属，回调不在框架锁内执行；停止中、Unloading、Disposed 拒绝。清理失效或 panic 不阻断其他动作，最终失败进入 DisposeReport，Driver 异常退出仍交付责任。',
       'fiber_effect_scope.rs', '')

review('FiberEffectScope::new_resource_group',
       '从当前稳定效果 epoch 创建组；组绑定的 epoch 不随后续恢复重新打开。创建属于本次稳定 effect 轮次的嵌套资源组；Pending 登记后跨恢复应用存活。组显式关闭、父轮次关闭后拒绝新子登记，并等待已接收的清理。',
       'fiber_effect_scope.rs', '')

review('FiberEffectScope::get_effects',
       '读取当前稳定 Fiber effect 轮次及嵌套元信息。显式清理完成后条目移除，停止后不重新开放旧组；不提供服务调用授权。',
       'fiber_effect_scope.rs', '')

review('EffectHandle::is_active',
       '同步读取资源逻辑活性：自己的 cleanup 已被领取、所属 effect 轮次或祖先组封闸时立即为 false，即使异步清理还没完成。is_disposed 仍只表示清理结果已完成，两者含义独立。独立移交的 cleanup 没有旧 owner 约束。',
       'fiber_effect_scope.rs|cleanup_ownership.rs', '')

review('Context::loader',
       '取得当前服务 Realm 中发布的同一个 LiveLoader；插件视图按本本次运行声明的依赖绑定读取，未声明或本次运行结束时明确报错。未装配时 Missing，不隐式创建加载器。官方 LoaderPlugin 原子发布其实际使用的 LiveLoader。',
       'context_loader.rs', '需要 loader feature。文件解析、JS 模块导入及安装授权不由这个 getter 执行。')

review('loader::LiveLoader::fiber',
       '按 key 保留当前真实实例的控制句柄；禁用、删除或未知 key 返回 None。已取得的句柄可以在条目删除后查看最终状态，不转移父插件清理责任。',
       'context_loader.rs', '')

review('loader::LiveLoader::config',
       '按具体插件类型读取已经准备的保存配置，停用项仍可读；未知 key、插件类型不符和待确认配置分别报 Missing、WrongPluginType 和 Uncertain。读取不更新配置，也不调用业务代码。',
       'context_loader.rs', '返回 Plugin::Input，不是原始文件文本或任意 JSON；外部绕过加载器直接更新 Fiber 时，保存配置不自动同步。')

review('loader::LiveLoader::settle',
       '在同一串行队列内确认此前已接收操作，检查当前实例及尚未确认的配置结果，然后返回各项快照。Pending、Failed 和禁用项都按实际状态返回；关闭、递归等待及回复丢失沿用既有错误协议。',
       'context_loader.rs|loader_live.rs', '不是永久静止保证；后续命令、服务变化和外部 Fiber 操作仍可改变状态，不保证把 Pending 变成 Active，也不代表所有子树整体事务。')

review('Context::new_event_namespace',
       '从当前运行时分配一个新的事件命名空间编号。分配编号不会改变当前 Context，也不会登记监听；后续通过 with_event_namespace 选择这个空间。事件索引同时使用类型名称和空间编号。',
       'runtime_interfaces.rs|staged_events.rs', '命名空间与事件 EventScope 分开；根空间的全事件检查不跨入其他空间。跨进程 SDK 当前只暴露各事件空间的广播，没有完整 EventScope 路由。')

review('Context::with_event_namespace|PluginRunContext::with_event_namespace',
       '返回选择指定事件命名空间的派生视图，拒绝来自其他运行时的编号。监听、检查和 once 在所选空间内执行；PluginRunContext 的派生视图仍使用原一次运行和清理责任。弱 Context 也保留空间编号。',
       'runtime_interfaces.rs|staged_events.rs', '命名空间与事件 EventScope 分开；根空间的全事件检查不跨入其他空间。跨进程 SDK 当前只暴露各事件空间的广播，没有完整 EventScope 路由。')

review('InjectSpec::require_in|InjectSpec::optional_in',
       '声明指定 Realm 的依赖，同一 Rust 服务类型的不同 Realm 不合并；同一位置必需声明覆盖可选声明。校验 Realm 的服务类型，绑定时保留运行时和位置编号，外部运行时编号不能与本地位置重合并误选服务。',
       'runtime_interfaces.rs|dependency_config.rs', '外国运行时的必需依赖保持 Pending，不会自动转换成本运行时的位置；取得派生 Context 时会明确报 ForeignRuntime。')

review('Context::event_scope',
       '读取当前 Context 所选事件范围的引用，可克隆后交给 EventRouting。这个 getter 不创建新范围，不改变视图，也不登记资源。',
       'runtime.rs|unit/event/tests.rs', 'EventScope 只参与事件接收范围选择，不代表服务位置、会话权限或资源清理边界。')

review('Context::with_child_event_scope|PluginRunContext::with_child_event_scope',
       '在当前事件范围下创建一个新的子节点，并返回选择该节点的派生视图。每次调用得到不同位置，父视图保持不变；PluginRunContext 的派生视图仍共享原一次运行和资源清理责任。',
       'runtime.rs|unit/event/tests.rs', '它不创建服务副本或独立资源所有者。需要局部清理组时使用 new_resource_group，需要附属插件时使用 mount。')

review('Context::with_event_scope|PluginRunContext::with_event_scope',
       '返回选择已有事件范围的派生视图，检查范围属于同一 Runtime；传入其他运行时的范围会返回错误。它不会创建新的范围节点，也不修改父视图；PluginRunContext 继续使用原一次运行。',
       'runtime.rs|unit/event/tests.rs', '服务 Realm 和资源所有权保持原设置；进一步按监听元数据筛选使用 EventDispatch::filter。')

review('Context::root|Context::extension|Context::with_base_url|Context::base_url|PluginRunContext::with_base_url',
       '派生视图继承类型化扩展值和基础地址，修改时复制后覆盖，不改动父视图。root 在同一运行时重建根视图。',
       'native_compatibility.rs', '以 Rust 类型为键，不接收 JS 任意属性和属性描述。root 没有通用的可变属性表。')

review('Context::fiber|FiberHandle::context|FiberHandle::parent_context',
       '按实例编号从同一运行时取得句柄。活跃实例返回本次运行的 Context；等待依赖或已经结束时返回不能登记资源的管理视图。初始化记录准备完整后才公开，避免并发停止暴露半初始化状态。',
       'native_compatibility.rs|context_authority.rs', '实例移出注册表后，Context::fiber 返回 None；TS 可以保留已卸载对象。Context 不能恢复资源登记权限，管理视图仍可装配独立插件，不能当作安全隔离。')

review('Context::new_realm',
       '为指定 Service 类型分配当前 Runtime 内唯一的服务位置编号。它不改变当前 Context，也不创建服务实例；提供服务的插件和使用方随后选择同一位置才能找到彼此。',
       'runtime.rs|unit/service/tests.rs', '')

review('Context::with_realm|PluginRunContext::with_realm',
       '返回为指定 Service 选择已有 Realm 的派生视图，不改变父视图。拒绝来自其他 Runtime 或绑定其他 Service 类型的位置；读取和发布只访问所选位置。',
       'runtime.rs|unit/service/tests.rs', '')

review('Context::lookup_service',
       '按当前视图的服务位置读取已发布目录，校验名称和 Rust 类型，返回 Arc。这个反射入口不经过 PluginRunContext 的依赖声明检查。',
       'runtime.rs|unit/service/tests.rs|service_reflection.rs', 'Arc 只保留值的内存；调用期间保留外部资源应使用 lease 或 ServiceRef。读取本次运行的依赖应走 PluginRunContext::get，不能把反射查询当作权限隔离。')

review('PluginRunContext::service_snapshot',
       '先读取本次运行自己暂存或已发布的服务，再读取声明的依赖。服务位置不同则不向其他位置回退；内置日志服务可直接访问。绑定在使用方清理结束后释放。',
       'service_bindings.rs|owned_children.rs|logger.rs|service_reflection.rs', '仅返回 Arc 数据快照，不取得调用租约，也不延长提供方外部资源寿命；普通业务调用使用 get().call/call_async/invoke。它不是 get 的别名。')

review('Context::peek_service',
       '显式选择 ServiceVisibility::Published 时只读已提交服务；IncludingStaged 还可以查看启动时暂存的值。不要求声明依赖，也不会使等待依赖的插件启动。取消或失败会撤回暂存记录，后续插件可重新发布。',
       'service_reflection.rs', '用 Option 和 Result 分别表示缺少值与错误。停止接收新调用时就撤回目录，这个时点比 TS 早。')

review('Context::with_intercept|Context::intercepts|PluginRunContext::with_intercept',
       '按服务类型保存有序配置列表，派生视图修改不影响父视图。原始读取会按要求的 Rust 类型转换并筛选。',
       'unit/service/tests.rs', '原始类型读取会过滤不匹配的 T；需要类型检查和合并时使用 InterceptedService 与 resolve_intercept。')

review('Context::query',
       '按顺序查询；None 继续，Some 立即返回，错误立即结束。 发送前检查见 on_dispatch；Context 正常调用先检查再选择监听，显式快照保留创建时选择的监听和检查。 普通 plugin 的监听和检查在注册时公开。显式候选的事务模式下，本次运行自己的 Context 可使用尚未公开的项，其他运行看不到；高级宿主可选用 publish_events 改为即时公开。提交时按注册编号去重，已消费 once 不会恢复，移除候选也会释放旧快照捕获的回调。',
       'unit/event/tests.rs|events_compatibility.rs|dispatch_policy.rs|staged_events.rs|unit/event/local_publication.rs', 'Some(false) 也是有效回答。TS 的返回值判断规则由 serial/bail 适配；Rust 按回调角色选择调用方式。')

review('Listener::responder',
       '按顺序查询；None 继续，Some 立即返回，错误立即结束。',
       'unit/event/tests.rs|events_compatibility.rs', 'Some(false) 也是有效回答。TS 的返回值判断规则由 serial/bail 适配；Rust 按回调角色选择调用方式。')

review('Context::waterfall',
       '消费绑定快照并按顺序执行 mapper/middleware，next 拥有剩余续链，run 调用即启动、丢弃等待仍继续。保存与 clone 共享游标，每次消费剩余监听；队列空后可重复调用 terminal，符合固定 4.0.5。普通类型化监听直接返回可短路的结果。 常用调用只传事件参数，默认 Broadcast；需要定向时从 with_event_routing 派生视图。',
       'ts_primitives.rs|async_primitives.rs|event_invocation.rs', '老 observer 没有类型化输出，明确报错；可用 Listener::new/sync 和 Option 输出表达 undefined。terminal 使用 Fn + Sync 支持重复调用；DSH Host 的 FnOnce terminal 由适配层保留单次策略。保存续链仍会保留未调用监听的 owner；不要持有它等待这些 owner 退出。')

review('Listener::mapper|Listener::around|EventNext::run',
       'mapper 转换参数，around 决定是否调用下一层；next 拥有续链，run 调用即启动，返回的 Future 不借用句柄。保存或 clone 的 next 共享剩余游标，消费完监听后可再次调用 terminal。',
       'unit/event/tests.rs|async_primitives.rs', '普通 waterfall 按固定 4.0.5 允许重复 next；高级 EventDispatch 和 DSH 适配的单次策略另列。显式 Args 代替 TS 捕获的参数；不接管任意用户 Future 内部的 Ready await。')

review('ListenerOptions::scoped|ListenerOptions::global|ListenerOptions::priority',
       '按运行时、事件范围的祖先关系和整数优先级选择监听。GlobalOnly 只选择全局监听；Broadcast 还包括各个范围的监听。',
       'unit/event/tests.rs|events_compatibility.rs', '需要进一步按注册位置筛选时使用 EventDispatch::filter；它与范围设置分开，不执行 JS 任意 this 谓词。')

review('ListenerOptions::once',
       '并发派发最多执行一次。最后一次回调结束后自动删除注册并释放捕获资源；清理使用弱引用避免循环引用，也处理回调先于清理句柄登记而结束的情况。',
       'unit/event/tests.rs|once_cleanup.rs|unit/event/once_cleanup.rs', '')

review('Listener::observer',
       '把回调封装为有明确参数类型的异步操作；释放目录锁后登记本次执行。注销会等待已经开始的回调结束。',
       'event_lifecycle.rs|unit/event/tests/dispatch_isolation.rs', 'Rust 闭包身份不等于 JS 回调身份；注销通过返回的 EffectHandle，尚无按原闭包对象寻找并注销的接口。')

review('ListenerContext::is_cancelled|ListenerContext::cancelled',
       '同时观察本次监听和所属插件的取消信号。正常退出先拒绝新调用；框架先登记等待关系，再通知退出。',
       'event_lifecycle.rs|event_lifecycle/wait_cycles.rs', '')

review('CallbackError::new|CallbackError::with_source',
       '保存说明文字或保留原始错误来源，发送结果记录对应监听的注册身份。',
       'unit/event/tests.rs', '不拼接 JS 调用方和定义方的堆栈。')

review('CleanupFailure::label|CleanupFailure::kind',
       '读取框架记录的错误标签和类别。原始用户错误保留为来源；生命周期日志不会调用用户错误的 Display。',
       'lifecycle/shutdown.rs|unit/effect/tests.rs', '')

review('GenerationCancellation::is_cancelled|GenerationCancellation::cancelled|PluginRunContext::cancellation|PluginRunContext::is_cancelled|PluginRunContext::cancelled',
       '资源登记与取消分开控制。retire 先拒绝新调用，旧调用结束后发取消；dispose 立即发取消。通知在释放内部锁后执行。',
       'unit/effect/tests.rs|event_lifecycle.rs', '')

review('EffectHandle::dispose',
       '同一清理动作只开始一次，由框架任务执行完成。取消等待不会取消清理；重复调用共用结果，并检测递归等待。 使用统一的实际等待顺序；emit_now 的异步回调从首次轮询起建立独立调用链，已经返回的发送方不再算等待祖先。',
       'unit/effect/tests.rs|lifecycle/mixed_waits.rs|event_detach.rs', '')

review('PluginRunContext::owned_cleanup',
       '登记可以移交的自定义清理，返回不可 Clone 的 OwnedCleanup。未移交时由本次插件运行负责，普通服务、监听和任务句柄不能转换成这个类型。',
       'cleanup_ownership.rs|type_contracts.rs', '只登记清理，不运行初始化；传入闭包里的 Context 仍属于原来的定义位置。')

review('OwnedCleanup::detach|PluginRunContext::adopt_cleanup',
       '在资源登记锁内交接唯一清理责任，拒绝已经开始的清理和正在关闭的插件。接收失败会把句柄放在错误中交还；只允许同一 Runtime，不积累包装层。',
       'cleanup_ownership.rs|type_contracts.rs', '这里只移动自定义清理；服务、监听、后台任务和子插件的运行权不会一同转移。')

review('OwnedCleanup::dispose|OwnedCleanup::is_disposed|DetachedCleanup::dispose|DetachedCleanup::is_disposed',
       '显式等待清理或查询结果；取消等待不停止框架任务。丢弃 DetachedCleanup 会请求清理并报告未观察到的错误，日志不格式化用户错误对象。',
       'cleanup_ownership.rs|unit/effect/ownership.rs', '丢弃句柄不代表清理已完成；宿主关闭执行器前仍需显式等待。')

review('EffectHandle::meta|EffectHandle::is_disposed',
       '读取具名存活清理记录、递归 scope 子树及已完成标记；手动释放后从 generation 集合移除。',
       'native_compatibility.rs|effect_scopes.rs', '关闭开始后 gate 中记录已取走，不是完整在途资源诊断树。')

review('FiberHandle::get_effects|PluginRunContext::get_effects',
       '读取具名存活清理记录、递归 scope 子树及已完成标记；手动释放后从 generation 集合移除。 也合并稳定 Fiber effect 轮次的元信息，Pending 期间仍可观察；不重新授予旧运行权限。',
       'native_compatibility.rs|effect_scopes.rs|fiber_effect_scope.rs', '关闭开始后 gate 中记录已取走，不是完整在途资源诊断树。')

review('FiberHandle::id|FiberHandle::state|Runtime::snapshot',
       '读取稳定的实例编号和当前状态。枚举时先复制实例句柄，释放注册表锁后再逐项读取状态。',
       'lifecycle.rs|runtime.rs', '全部实例的状态不保证来自同一时刻。')

review('FiberHandle::inject',
       '在控制锁内复制当前已提交 payload 的依赖声明，不重新执行 Plugin::inject。apply 前和 Pending/Failed 可读；未提交或被否决的候选不改变视图，依赖变化提交后读取新声明，最终 payload 退休后返回 None。所得元数据可独立保留和修改，不授予服务访问权。',
       'fiber_inject.rs', '返回类型化元信息列表，不提供可修改框架依赖的 JS 字典或配置值。')

review('InjectSpec::entries',
       '按声明顺序复制名称、Rust 类型、必需标志、Realm 和配置层数。同位置声明已归并且必需覆盖可选，不同 Realm 分开；不读取服务值或执行合并函数，修改副本不改变依赖与访问检查。',
       'fiber_inject.rs', '')

review('FiberHandle::wait_state',
       '先订阅变化，再检查状态，避免漏掉更新。ready 等待当前生命周期操作结束；wait_state 等待更新的修订或最终结束，并检测循环等待。',
       'lifecycle.rs|lifecycle/configuration.rs', '失败或等待依赖时通常返回 Ok 和状态快照，不像 TS await 那样抛启动错误。wait_state 不会主动启动新的生命周期操作。')

review('FiberHandle::restart',
       '按顺序处理重启命令，重新创建本次运行的资源，保留实例编号和已提交配置。失败后不会自动无限重试。',
       'lifecycle.rs|lifecycle/configuration.rs', '')

review('FiberHandle::prepare_update|PreparedPlugin::prepare|Plugin::prepare|Plugin::name',
       '接收插件前读取名称和身份，准备配置并检查依赖；panic 转为错误，拒绝空名称、无效声明和错误配置。prepare_update 保存配置修订号。',
       'lifecycle/preparation_boundaries.rs|lifecycle/configuration.rs', 'prepare 同步执行，早于等待服务依赖。结构化配置错误和转换可使用 SDK 的 ConfigSchema；不执行 JS StandardSchema 对象，依赖就绪后的通用解析由 InternalConfig 与声明的配置协议处理。')

review('Plugin::inject',
       '接收插件前读取名称和身份，准备配置并检查依赖；panic 转为错误，拒绝空名称、无效声明和错误配置。prepare_update 保存配置修订号。 默认返回 InjectSpec::none()，没有依赖时可以省略实现；FunctionPlugin 通过既有 builder 声明依赖。',
       'lifecycle/preparation_boundaries.rs|lifecycle/configuration.rs|author_primitives.rs', 'prepare 同步执行，早于等待服务依赖。结构化配置错误和转换可使用 SDK 的 ConfigSchema；不执行 JS StandardSchema 对象，依赖就绪后的通用解析由 InternalConfig 与声明的配置协议处理。')

review('FiberHandle::update_prepared|PluginRunContext::on_update|UpdatePreview::previous|UpdatePreview::candidate',
       '修订检查、释放锁后控制审查、目标漂移重审；否决不提交；Keep 更新权威输入，依赖声明变化强制 Restart。',
       'configuration_live.rs|lifecycle/configuration.rs|lifecycle/convergence.rs', '不是 TS next/noSave middleware；typed preview 同时校验 Plugin TypeId 与 Input。')

review('FiberHandle::update',
       '普通更新接收插件类型与原始配置，同步准备并捕获本实例当前配置修订，再立即开始同一更新命令。返回等待拥有句柄，丢弃等待不取消已开始的提交；准备错误与提交错误分别保留，提交结果仍区分 Committed/Vetoed、提交后启动失败与结果未知。需要先审查候选时使用 update_prepared。',
       'author_primitives.rs|configuration_live.rs|lifecycle/configuration.rs', 'Rust 用插件泛型确定配置类型；当前更新控制仍是 typed preview/Keep/Restart，不执行 TS next/noSave middleware。')

review('loader::LiveLoader::update',
       '接收加载项 key、预期修订及原始配置，调用同一个候选校验和提交实现。原始非 Send 配置同步准备，不进入工作任务；运行中、禁用项与 Pending 项继续保留原定义、修订检查和失败结果。未进入命令队列的等待被丢弃不会提交，入队后沿用加载器结果未知与 refresh 规则。',
       'loader_live.rs', 'Loader 管理操作需要显式 key 和预期修订；预审候选使用 prepare_update/update_prepared。')

review('Plugin::config_protocol|ConfigProtocol::new|ConfigProtocol::with_metadata',
       '插件在定义上声明可选的原始配置解析、输入投影及 schema 元数据。普通 plugin 安装通过同一个 PreparedPlugin 构造保留声明，准备声明发生 panic 时作为 PreparationError 返回且不登记实例。解析器仍接收真实插件定义，投影必须保留输入 Arc 身份；不增加全体 Config 的 Clone/Send/Serialize 约束。Loader 可以显式覆盖候选协议。',
       'author_primitives.rs|config_protocol.rs', 'Rust schema 元数据是作者显式提供的值，不推测类型字段或执行 JS schema 对象。')

review('PluginRunContext::on_update_decision',
       '修订检查、释放锁后控制审查、目标漂移重审；否决不提交；Keep 更新权威输入，依赖声明变化强制 Restart。 固定 DSH 的 internal/config 校验可在此读取准备后候选，重查运行时登记名称；冲突否决保留旧输入、修订和一次运行，重启撤回旧预审。',
       'configuration_live.rs|lifecycle/configuration.rs|lifecycle/convergence.rs|internal_config.rs', '不是 TS next/noSave middleware；typed preview 同时校验 Plugin TypeId 与 Input。')

review('TraceContext::new_resource_group',
       '从调用方精确代次取得已有 owner 与执行器信息，仍校验调用方 Fiber 存在。从调用方 Context 的弱本次运行访问创建由框架管理的资源组，清理归调用方本轮运行；定义方和原对象不改变。不从 root 或已结束 Context 推导权限，停止与登记由既有本次运行开关决定，重绑定不恢复旧本次运行。复用 ResourceGroup 的 acquire 完成登记与初始化交付。',
       'service_tracker.rs', '用于固定 Service.tracker.property=ctx 的贡献归属，不实现任意 JS Proxy 属性拦截、associate 或 noShadow。')

review('Context::service_inventory|sdk::ReflectView::store',
       '在同一目录锁内复制全部 Realm 的服务元数据与值快照，按名称、位置和提供服务的插件排序；Published 排除候选，IncludingStaged 显式包含候选但不满足依赖。提供服务的插件失败或退出撤回相应记录，不执行业务 getter/check，也不取得服务调用租约。',
       'directory_inventory.rs', '只读类型化快照，不公开可变 JS store；值 Arc 只保留数据内存，调用仍使用 ServiceRef/lease。')

review('sdk::ReflectView::props',
       '从已发布目录按当前 Context 的精确服务位置筛选属性，ServiceKind 区分 Service 和 Accessor。枚举不执行属性读取或可用性回调，不添加依赖权限；同类型的其他 Realm 不混入当前属性表。',
       'directory_inventory.rs', '')

review('ServiceInfo::value|ServiceInfo::same_position|ServiceInfo::provider_fiber',
       '读取固定的数据值、检查给定 Context 的服务位置、或在来源运行时按原 FiberId 查提供服务的插件。值读取按 Rust 类型 downcast，错误类型返回 None；其他运行时的位置不相等，不能解析其同号实例；owner 已移出注册表后返回 None。旧数据快照不会随 set 改写。',
       'directory_inventory.rs', '提供服务的插件查询是实时注册表读取，不保证与历史数据值处于同一修订。')

review('Context::event_listeners',
       '在当前事件命名空间枚举已发布普通监听、逐事件检查和全事件检查的只读元数据；按登记序号排序。排除候选、撤回、once 已消费和封闸本次运行，不执行检查或取得回调执行权，旧快照不消费 once、也不恢复执行权。',
       'listener_inventory.rs', '不暴露可变 hooks 数组；元数据 Context 沿用弱访问身份。')

review('ListenerInfo::event_name',
       '读取登记时固定的事件名称；全事件检查保留其内部角色名称，具体事件按 kind 区分。',
       'listener_inventory.rs', '')

review('PluginRunContext::config_ref|ConfigRef::snapshot',
       '通过弱引用读取当前已提交的配置和修订号；更新不会替换已取得的 Arc，插件本次运行结束后引用失效。',
       'configuration_live.rs|unit/lifecycle/controls.rs', '不是 JS 配置树的递归只读 Proxy。Arc 中的 Mutex、Atomic 等仍可修改内容；配置宜使用不可变值，运行状态放进 Service。旧 Input 不会自动变成新配置。')

review('FiberHandle::replace_instance',
       '先停止并清理旧实例，移出注册表后创建替代实例；附属插件沿用替换开始时的实际清理 owner，并在新准入时检查其代次仍开放。原定义 Context 不因清理责任移交而改写；新实例未能交付时会请求回收。',
       'lifecycle.rs|lifecycle/convergence.rs|lifecycle/shutdown.rs|plugin_ownership.rs', '只替换一个实例，不加载新的 Rust 机器码或批量转发别名。需要旧调用继续完成的在线换版应看 ServiceSlot。')

review('FiberHandle::dispose',
       '先检查循环等待，再拒绝新操作、撤回服务和监听，等待清理完成，返回最终状态和清理失败列表。 InternalPlugin 在登记后、首次接受停止和移除后同步派发通知前沿；不能否决生命周期。直接 dispose 先使取消信号可读，再执行 Stopping 监听，正常 Driver 在该同步前沿完成后才进入清理，多线程也遵守该屏障。自身未提交的启动使用 cancellation，不依赖候选监听公开。 使用统一的实际等待顺序；emit_now 的异步回调从首次轮询起建立独立调用链，已经返回的发送方不再算等待祖先。',
       'lifecycle.rs|lifecycle/mixed_waits.rs|event_lifecycle/wait_cycles.rs|internal_plugin.rs|event_detach.rs', '')

review('Context::spawn',
       '创建独立运行的插件；交付句柄前取消会请求停止，交付后丢弃句柄仍会继续运行。不继承父插件本次运行的依赖绑定。 InternalPlugin 在登记后、首次接受停止和移除后同步派发通知前沿；不能否决生命周期。直接 dispose 先使取消信号可读，再执行 Stopping 监听，正常 Driver 在该同步前沿完成后才进入清理，多线程也遵守该屏障。自身未提交的启动使用 cancellation，不依赖候选监听公开。',
       'runtime.rs|lifecycle/convergence.rs|internal_plugin.rs', '与 TS 自动父子管理不同；需要父插件负责时使用 mount。')

review('PluginRunContext::mount',
       '在子插件开始执行前登记清理责任和父子关系；未交付的子插件也会在取消时清理。父插件退出时等待子插件结束，手动卸载成功后移除记录。',
       'native_compatibility.rs|owned_children.rs|service_bindings.rs|plugin_ownership.rs', '需要保留移交权时使用 mount_transferable；普通控制句柄不能恢复移交权。服务依赖、事件范围和定义位置不因父子关系而改变。')

review('PluginRunContext::defer|PluginRunContext::defer_sync',
       '只登记结束时的清理动作；停止后拒绝新登记，按登记的相反顺序逐项等待。单项失败不跳过其余清理。',
       'unit/effect/tests.rs|native_compatibility.rs', 'defer 只登记清理；需要立即初始化并登记返回的 disposer 时使用 effect/effect_async。')

review('PluginRunContext::provide_optional|PluginRunContext::provide_checked',
       '暂存服务，本次运行自己可以读取；全部检查成功后与其他资源一起公开。撤回只影响这次发布，并等待使用方完成。可发布暂时没有值的服务位置；可用性检查返回 false 或 panic 时不启用依赖方。',
       'service_bindings.rs|event_lifecycle/publication.rs', '拒绝会使退出互相等待的循环依赖。按每个使用方配置判断可用性请使用 provide_for；不提供 JS 动态服务名称或任意控制钩子。')

review('ServicePublication::set|ServicePublication::refresh',
       '只修改自己这次发布的服务；set 保留发布身份。refresh 释放内部锁后重新检查可用性，提交前检查修订，再通知依赖方。 set 在原 owner Context 执行 InternalSet 控制链，next 才提交，返回 bool 表示是否接受，false 可否决；可改写类型正确的新值，回调内 next 返回后已能读取提交值。控制回调不持框架锁。发布凭据仍只能更新精确 occurrence，清理期间原有更新能力保留。',
       'service_bindings.rs|control_primitives.rs',
       '不提供任意筛选后跨多个提供方通知，或 TS internal/set/get 的通用中间件。')

review('PluginRunContext::on_listen',
       '四类检查共用回调存储、登记准入和资源撤销；指定事件和通用检查共用筛选实现，保留各自请求类型及索引。先判断旧检查能否取得调用资格，再判断递归；已撤销和 once 已消费的检查不阻止重入，仍有效的递归检查拒绝。为指定事件登记同步检查，可拒绝注册或替换回调和选项。按范围、优先级和 prepend 排序；显式候选的事务模式在提交前仅本次运行可见。停止后拒绝新检查，等待已开始的检查完成；panic 和递归注册返回错误。 普通 plugin 的监听和检查在注册时公开。显式候选的事务模式下，本次运行自己的 Context 可使用尚未公开的项，其他运行看不到；高级宿主可选用 publish_events 改为即时公开。提交时按注册编号去重，已消费 once 不会恢复，移除候选也会释放旧快照捕获的回调。 检查现在可 wrap/wrap_async 包装回调并保留返回值、错误及 next；显式异步包装会提升同步回调的执行形态。takeover 返回替代 disposer 后短路后续检查和默认登记；通过 request.owner 保持原调用方的资源归属。允许不同事件的有界转注册，同事件递归仍拒绝。',
       'listener_policy.rs|revoked_checks.rs|staged_events.rs|unit/event/local_publication.rs|control_primitives.rs',
       '接管者负责用原 owner 管理替代资源，并按原 options 实现定制注册的 once/scope 规则；框架不另行执行被替换的默认注册。')

review('ListenerRegistration::context|ListenerRegistration::listener|ListenerRegistration::kind|ListenerRegistration::options|ListenerRegistration::with_listener|ListenerRegistration::with_options',
       '检查函数取得调用方 Context 和类型正确的回调、选项；可以替换回调或选项，不能替换资源所有者。',
       'listener_policy.rs', '')

review('ListenerOptions::is_once|ListenerOptions::is_global|ListenerOptions::is_prepend|ListenerOptions::priority_value',
       '读取监听选项，不修改注册，也不取得回调执行权。',
       'listener_policy.rs', '')

review('Runtime::new|Runtime::context|Runtime::observations',
       '宿主传入 Tokio 执行器。同一 Runtime 的根视图共享服务目录、插件登记、状态观察和日志；不同 Runtime 分开管理。',
       'runtime.rs', '宿主必须在停止执行器前卸载插件。丢弃 Runtime 不会自动等待所有插件退出。')

review('InjectSpec::none|InjectSpec::require|InjectSpec::optional',
       '按 Service 声明去重，重复项 required 覆盖 optional；同名不同类型在准备时拒绝。配置使用 require_configured/optional_configured。',
       'unit/service/tests.rs|lifecycle/preparation_boundaries.rs|dependency_config.rs', 'JS 动态数组和装饰器使用 Rust 类型和方法表达。')

review('InjectSpec::require_configured|InjectSpec::optional_configured',
       '用服务自己的 Intercept 类型声明每条依赖的配置。顺序是基础配置、父 Context、依赖声明、本地 Context、显式 head；不同插件互不修改。声明配置变化后重新启动，不能 Keep 旧配置。',
       'dependency_config.rs', '配置比较只比较共享值的身份，不执行用户的 PartialEq。重新创建的配置即使内容相同，也会安全地重新启动。')

review('PluginIdentity::of|PluginIdentity::unique|Plugin::identity|PreparedPlugin::identity',
       '结构体插件默认按 Rust 类型分组；函数插件创建时分配唯一身份，复制后保留相同身份。身份计数溢出会明确失败。',
       'native_compatibility.rs', '不按 JS 函数、类或对象自动识别，也不把同名但不同实现视为别名。')

review('PreparedPlugin::name|PreparedPlugin::dependencies',
       '读取接收操作前已固定的名称和归一后的依赖，不再次运行插件代码。',
       'native_compatibility.rs|lifecycle/preparation_boundaries.rs', '')

review('Plugin::apply|sdk::FunctionPlugin::new|sdk::FunctionPlugin::inject|sdk::FunctionPlugin::validate',
       '函数插件保留自己的实现身份，可以校验和转换配置。apply 自动在 Runtime FIFO 反应队列运行，每次 poll 前检查停止与依赖证据，防止自停后的排队续体再次执行。变化证据才在释放锁后重检使用服务的插件，未变化的判定不重启 apply。panic 转为失败；取消等待当前 poll 结束并实际释放 Future，随后才清理本轮资源。',
       'native_compatibility.rs|lifecycle/preparation_boundaries.rs|async_primitives.rs', '返回值必须是 Result<()>。清理使用明确登记的句柄，不自动识别返回函数或生成器；无法强行中断不返回的用户 poll。')

review('Context::registry|RegistryView::fibers|RegistryView::get|RegistryView::has|RegistryView::len|RegistryView::is_empty|RegistryView::fibers_of|RegistryView::plugin_fibers|RegistryView::has_plugin|RegistryView::delete_plugin',
       '枚举同一运行时当前登记的实例，按 FiberId、插件类型或 PluginIdentity 查找。批量删除先检查递归，通知所有选中的实例停止，再逐项等待并收集结果。',
       'native_compatibility.rs|registry_removal.rs', 'len 计算插件实例数，不是 TS 按实现分组的 Map 大小。没有完整的 JS Map 遍历接口、实现解析和别名替换。')

review('loader::ServicePlacement::isolated|loader::ServicePlacement::shared|loader::EntrySpec::place',
       '明确选择单项或整组的服务位置，拒绝重复位置和外来 Realm。整组只创建一次位置，子组和单项可以覆盖。',
       'loader_plan.rs|loader_groups.rs', '')

review('loader::EntrySpec::new|loader::EntrySpec::disabled|loader::EntrySpec::dependencies|loader::LoadEntry::id|loader::LoadEntry::group|loader::LoadEntry::plugin_key|loader::LoadEntry::config|loader::LoadEntry::declared_dependencies',
       '读取或设置本次加载的条目。禁用项跳过解析；预先声明的依赖必须与插件实际声明的依赖集合一致。',
       'loader_plan.rs', '不是可持久化、运行中可更新的 TS Entry 配置树，也不执行 JS 禁用条件表达式。')

review('loader::LoadPlanBuilder::new|loader::LoadPlanBuilder::root|loader::LoadPlanBuilder::add_group|loader::LoadPlanBuilder::add_entry|loader::LoadPlanBuilder::build|loader::LoadPlan::entries',
       '检查计划编号，按树中插入顺序遍历；拒绝外来组、空 key、无效依赖与重复位置。编号增加会检查溢出。',
       'loader_plan.rs|loader_groups.rs', '运行中修改配置树及文件热更新尚未提供。')

review('loader::LoadPlan::execute|loader::PreparedLoad::new',
       '按顺序解析并启动，单项错误不阻断后续。取消未完成的加载时，先按相反顺序通知所有已创建插件停止，再等待结果；即使回滚执行器已停止，也会同步发出停止请求。',
       'loader_plan.rs|loader_rollback.rs', 'Mounted 只表示已经返回控制句柄，可能是 Pending 或 Failed，必须查看 Fiber.state。单项失败不会撤销其他项；尚无动态模块导入和配置持久化。')

review('loader::LoadPlan::execute_owned',
       '按相同的分组、配置和依赖规则，把加载项交给父插件的本次运行负责清理。父插件结束、启动失败或加载中取消时会回收子插件；已关闭父插件不再解析后续启用项，禁用项仍保持禁用。',
       'loader_owned.rs', '单项失败不撤销其他已交付子插件；返回的 Mounted 仍需检查状态。分组不改变依赖声明，也不是运行中可修改的配置文件树。')

review('ObservationHub::new|ObservationHub::subscribe|ObservationHub::log|ObservationSubscription::unsubscribe',
       '按主题、频道和最低级别筛选。释放内部锁后独立调度，阻止不同 Runtime 间递归导出。取消订阅只移除这次登记，已经选中的回调可以完成。',
       'unit/observation/tests.rs', '默认每条消息为每个观察者创建任务，没有队列上限、可靠顺序或重放。统一日志另有独立入口。')

review('PluginRunContext::observe',
       '订阅属于插件本次运行；启动未提交或已经取消时跳过新调用，卸载时撤销订阅。',
       'unit/observation/tests.rs', '不是同步控制接口；退出不会统一等待已经开始的观察回调。')

review('Context::logger_service|Context::logger|Context::named_logger|LoggerService::named',
       '框架统一管理日志状态，以插件名称或明确传入的名称创建日志对象，合并类型化的名称和级别配置。',
       'logger.rs', 'logger 是明确调用的方法。不是 JS 可调用服务对象，也不接收任意可变元数据。')

review('LoggerService::buffer|LoggerService::set_buffer_size',
       '有界运行时独立环形缓冲，容量缩小时截尾，零容量禁用，返回只读 Arc 快照。',
       'logger.rs', '')

review('LoggerService::failed_exports|LoggerService::exporter|LogSubscription::unsubscribe|PluginRunContext::log_exporter',
       '同步 exporter 快照在释放锁后运行，按命名阈值过滤；panic 隔离计数并阻止递归，插件注册随本次运行结束而移除。',
       'logger.rs', '已准入的 exporter 可以完成；仅在快照中被选中但尚未准入的项在撤销后跳过。插件卸载等待已准入导出完成；宿主 unsubscribe 只同步撤销，不等待。panic 行为不同于 TS。')

review('Logger::error|Logger::info|Logger::warn|Logger::debug|Logger::log',
       '按 TS LoggerLevel 阈值创建消息序号/时间/Fiber ID/参数；缓冲和 exporter 独立过滤，并转发 Observation。',
       'logger.rs', 'Error cause/AggregateError、任意对象 coercion 和可变 meta 未完整提供对应功能。')

review('Logger::format|Logger::code|Logger::color',
       'printf、自定义 formatter、多行长度限制、UTF-16 名称 hash 和相同调色板/ANSI；错误文本按单参数处理。',
       'logger.rs', '截断按 Rust Unicode 字符，非 JS UTF-16 slice；完整 JS Number/JSON coercion 仍需差分。')

review('PluginRunContext::spawn_task|TaskHandle::is_finished',
       '启动前先登记清理；取消信号和 abort 回收后台工作，结果/panic 独立汇报，完成后自动注销 effect，拒绝任务自等。',
       'tasks.rs|task_waits.rs|graceful_retirement.rs', '任务 join 已接入同一等待图；恶意 Future 析构 panic 与执行器强停仍是明确边界。')

review('TaskHandle::join|TaskHandle::dispose',
       '启动前先登记清理；取消信号和 abort 回收后台工作，结果/panic 独立汇报，完成后自动注销 effect，拒绝任务自等。 使用统一的实际等待顺序；emit_now 的异步回调从首次轮询起建立独立调用链，已经返回的发送方不再算等待祖先。',
       'tasks.rs|task_waits.rs|graceful_retirement.rs|event_detach.rs', '任务 join 已接入同一等待图；恶意 Future 析构 panic 与执行器强停仍是明确边界。')

review('PluginRunContext::timer|timer::Timer::timeout|timer::Timer::sleep|timer::Timer::interval|timer::Timer::interval_stream|timer::Interval::tick|timer::Interval::dispose',
       'timeout 和 interval 在调用时确定到期时间，async sleep 在首次轮询时开始计时。无法表示的截止时间返回 TimerError::InvalidDuration。周期错过时跳过，不积压无人等待的通知。定时任务属于插件，本次运行结束时停止。',
       'tasks_timers.rs', '时间使用 Duration，周期不能为零。不提供 JS 迭代器 return/throw、多个并发 next 或零和负数延时的自动转换。')

review('timer::Timer::debounce|timer::Timer::throttle|timer::Scheduled::call|timer::Scheduled::dispose',
       '每个调度窗口保留首次和最新一次参数，已到期但被慢回调阻塞的尾调用按序保留；按调用时间确定到期时间，支持省略末次回调和取消，释放内部锁后销毁用户值。',
       'tasks_timers.rs', '回调在所属后台任务中执行，不保证首次回调在 call 返回前完成。重入和长时间异步回调与 TS 的完整时序仍需补充对照。')

review('ServiceRef::caller|ServiceRef::provider|ServiceRef::call|ServiceRef::call_async',
       '显式绑定获取时的服务值、调用方 Context 与提供服务的插件身份；插件引用在 generation 结束后拒绝新调用，服务不隐式重绑定全局 Context。',
       'service_calls.rs', '替换为新 Arc 后已取得的 ServiceRef 仍指向旧值；已开始的 async call 需要调用方任务/取消协议管理，不自动复刻 JS Proxy。')

review('Context::resolve_intercept|ServiceRef::resolve_config|InterceptedService::merge',
       '关联 Intercept 类型保证写入类型；解析检查全部层并按 base→父→子→head 合并，错误类型含实际/期望类型诊断，merge 在释放锁后执行。',
       'service_calls.rs', '合并由 Service 实现明确策略；动态 JS 属性 shallow merge、Inject metadata、自动 callable/prototype 仍需原生协议。')

review('PluginRunContext::new_resource_group|ResourceGroup::new_child_group|ResourceGroup::defer|ResourceGroup::get_effects|ResourceGroup::cancellation|ResourceGroup::close',
       '组的执行器、owner 和祖先关系由所属 Generation 单点保存；资源组仍固定绑定该代次。根准入关闭后不能登记新后代，封闭准入与发出取消信号保持区分。父插件的本次运行拥有嵌套清理 scope；递归诊断、按登记的相反顺序逐项清理、错误聚合、祖先关闭信号与资源登记开关；等待图显式包含 generation，拒绝子清理等待外层。',
       'effect_scopes.rs', '业务 Service/listener 的自动嵌套采集尚未隐式绑定到 scope；需显式登记相应 disposer。')

review('sdk::PluginRunContextExt::acquire|sdk::PluginRunContextExt::acquire_async',
       '立即执行初始化，并登记返回的清理动作。异步初始化失败或调用者取消时回收已取得的资源；迭代器和异步流明确逐项收集。先登记清理责任再初始化，已关闭时不再开始新的初始化。',
       'effect_scopes.rs', '用 Result、闭包、迭代器和异步流明确区分操作，不自动识别 JS 对象形态。尚未覆盖 Future 析构发生 panic 的所有情况。 这是当前 generation 的高级借用/可取消初始化，不等同 stable Fiber owner 的 effect_async；后者调用即启动，丢弃等待仍继续。')

review('sdk::ResourceGroupExt::acquire|sdk::ResourceGroupExt::collect|sdk::ResourceGroupExt::collect_async',
       '立即执行初始化，并登记返回的清理动作。异步初始化失败或调用者取消时回收已取得的资源；迭代器和异步流明确逐项收集。先登记清理责任再初始化，已关闭时不再开始新的初始化。',
       'effect_scopes.rs', '用 Result、闭包、迭代器和异步流明确区分操作，不自动识别 JS 对象形态。尚未覆盖 Future 析构发生 panic 的所有情况。')

review('InvocableService::invoke|ServiceExtension::invoke|ServiceRef::invoke|ServiceRef::extend|ExtendedServiceRef::base|ExtendedServiceRef::extension|ExtendedServiceRef::call|ExtendedServiceRef::invoke',
       '类型化调用/叠加协议显式携带 caller；overlay 可委托或替换 base 调用，保持提供服务的插件身份、配置及本次运行有效性。',
       'service_calls.rs|logger.rs', '不是 JS 可调用对象/原型链；任意动态字段覆盖用 Rust 明确的 overlay 类型表达。')

review('sdk::DisposableList::new|sdk::DisposableList::len|sdk::DisposableList::is_empty|sdk::DisposableList::push|sdk::DisposableList::unshift|sdk::DisposableList::delete|sdk::DisposableList::clear|sdk::DisposableList::iter|sdk::ListDisposer::dispose|sdk::DisposableIter::next|sdk::DisposableList::into_iter',
       'Arc 身份列表、精确插入 token；头部后插先出、尾部先插先出，重复身份的 delete 只定位最后一次。clear 不重置序号，旧 token 不能误删新项；disposer 保留列表，用户析构在释放锁后。',
       'disposable_list.rs', '无 head 时按插入序号活迭代，看到后续尾部插入，耗尽后保持完成；有 head 时按 TS 返回快照。Rust Arc 对应对象身份，GC 时机不相同。')

review('EventDispatch::len|EventDispatch::is_empty',
       '检查事件类型和范围后取得监听快照；释放内部锁后排序并执行。TargetAndAncestors 向目标和父级选择，Subtree 向目标和后代选择，两者都包含全局监听并检查范围来源。已失效或已执行过的 once 不会再次执行。',
       'events_compatibility.rs|unit/event/tests.rs|event_subtree.rs|event_invocation.rs', '长度属于创建时的选择快照，不随插件退出改变；调用时仍检查监听是否可以进入。每个发送方式只处理对应角色。')

review('EventDispatch::emit_parallel|EventDispatch::query|EventDispatch::waterfall|EventDispatch::notify_serial',
       '检查事件类型和范围后取得监听快照；释放内部锁后排序并执行。TargetAndAncestors 向目标和父级选择，Subtree 向目标和后代选择，两者都包含全局监听并检查范围来源。已失效或已执行过的 once 不会再次执行。 发送前检查见 on_dispatch；Context 正常调用先检查再选择监听，显式快照保留创建时选择的监听和检查。',
       'events_compatibility.rs|unit/event/tests.rs|event_subtree.rs|dispatch_policy.rs|event_invocation.rs', '快照长度不随退出自动变化，可以用 filter 筛选注册信息。发送检查由 on_dispatch/on_any_dispatch 提供；不接收外部 JS 回调数组，各调用方式只处理对应角色。')

review('Context::prepare_dispatch',
       '先在释放锁后同步执行发送检查，再选择包含检查中新登记监听的快照，返回快照及检查后的参数。业务可在提交前完成准备，提交后调用；原生快照仍允许更换参数或执行模式，因此实际调用会用该次参数和模式重新检查；监听选择保持捕获时的集合。需要检查一次再提交通知时使用绑定参数与模式的 Context::dispatch。',
       'prepared_dispatch.rs|review_regressions.rs', 'mode 向预检查报告计划方式；原生调用仍重新检查实际方式和参数，不能用预检查绕过策略。准备不占用回调执行权；退休或已消费 once 的监听仍跳过。不是 JS 可变回调数组。')

review('EventDispatch::emit_now',
       '按快照顺序立即执行同步 observer/callback 并首次轮询异步 observer/callback，挂起后交给来源 Runtime。同步错误返回并停止后续，异步错误逐条传给 failed；报告回调的 panic 被隔离。',
       'prepared_dispatch.rs|review_regressions.rs|events_compatibility.rs|event_detach.rs|event_invocation.rs', '不执行 responder、mapper 或 middleware；同步返回不等待后台完成。发送检查失败拒绝整次派发。')

review('EventDispatch::emit_now_contained',
       '在返回前执行每个 observer 的同步回调或异步首次轮询；逐监听隔离参数复制、构造、轮询及销毁失败，将同步和异步错误连同注册编号交给 failed 后继续。挂起回调保留 claim，退出仍等待排空；旧快照不能复活 once 或退休监听。',
       'prepared_dispatch.rs|event_invocation.rs', '报告回调 panic 被隔离；检查失败仍返回错误并阻止通知。同步返回不代表异步监听完成，需等待全部监听时使用 emit_parallel。')

review('ListenerOptions::prepend|Listener::observer_sync|Listener::responder_sync',
       'prepend 使同优先级中后来加入的监听先执行；同步回调登记执行权和所属插件，panic 转为错误。退出仍等待已开始的回调完成。',
       'events_compatibility.rs', '整数 priority 是原生扩展；尚未提供同步 mapper/around。')

review('sdk::Accessor::readonly|sdk::Accessor::with_setter|sdk::PropertyContextExt::read_property|sdk::PropertyContextExt::write_property|sdk::PropertyContextExt::reflect|sdk::ReflectView::get|sdk::ReflectView::get_property|sdk::ReflectView::set_property|sdk::ReflectionExt::accessor|sdk::ReflectionExt::mixin_service|sdk::ReflectionExt::mixin_object',
       '计算属性复用 typed Service 槽位及原子提交；释放锁后执行 get/set、支持拒绝写入及 caller 标签。停止接收新操作后拒绝新调用，退役屏障通过 ServiceLease 等待在途调用；mixin 明确服务或对象来源。 计算属性定义直接按原绑定或可见目录取得受保护租约，不把定义查找当成 internal/get；属性自定义 getter/setter 不经过普通服务控制链，与固定 TS 分层一致。',
       'property_accessors.rs|control_primitives.rs',
       'SDK 组合入口；不是 JS 任意属性或 descriptor。已测另一线程在途 getter 排空；嵌套生命周期等待环由原生等待图检测，类型冲突沿用 Service 的永久声明政策。')

review('PluginRunContext::context|PluginRunContext::is_closing',
       '仅借出当前只读/装配视图；停止接收新操作立刻拒绝资源登记，不能通过 Context 恢复 PluginRunContext。',
       'context_authority.rs|type_contracts.rs|graceful_retirement.rs', '')

review('EffectHandle::request_dispose|ResourceGroup::request_close',
       '同步领取清理或封闭组开关，框架任务继续回收。监听接收新操作与其 Effect 清理领取共享同一锁；显式撤销返回后，普通派发及新通知预接收新操作均不再取得执行权，已有执行权继续排空。调用返回不代表异步清理或目录移除已完成。',
       'effect_scopes.rs|unit/effect/tests.rs|admitted_notifications.rs', '')

review('ServicePublication::remove',
       '消费唯一修改句柄并 await 这次注册 清理；旧凭据不能移除后继；Drop 不擅自卸载 scope 所有资源。',
       'service_lifetimes.rs|service_bindings.rs', '')

review('ServiceLease::provider|ServiceLease::call|ServiceLease::call_async',
       '目录或声明绑定解析后在 单次注册 admission 内取得阻止资源提前清理的引用；clone 共享 pin，最后释放后允许清理。call/call_async 每次派生独立临时 pin 与等待节点，允许同一租约的嵌套和并发调用，保留退休屏障与循环等待拒绝。lease_visible 显式读取当前宿主目录。',
       'service_lifetimes.rs|graceful_retirement.rs|service_calls.rs', '持有无关 idle lease 又等待同一 provider 结束会形成应用死锁；需先释放或用 call 归属。Arc 快照没有这一调用结束前不清理资源的保证。')

review('Context::lease|Context::lease_visible',
       '目录或声明绑定解析后在 单次注册 admission 内取得阻止资源提前清理的引用；clone 共享 pin，最后释放后允许清理。call/call_async 每次派生独立临时 pin 与等待节点，允许同一租约的嵌套和并发调用，保留退休屏障与循环等待拒绝。lease_visible 显式读取当前宿主目录。',
       'service_lifetimes.rs|graceful_retirement.rs|service_calls.rs|service_reflection.rs', '持有无关 idle lease 又等待同一 provider 结束会形成应用死锁；需先释放或用 call 归属。Arc 快照没有这一调用结束前不清理资源的保证。')

review('FiberHandle::request_dispose|FiberHandle::request_retire',
       'dispose 立即取消；retire 关闭入口、排空 lease/事件后取消任务并清理；可升级到取消，不能降级。request 仅请求，retire/report await 共享终态。 InternalPlugin 在登记后、首次接受停止和移除后同步派发通知前沿；不能否决生命周期。直接 dispose 先使取消信号可读，再执行 Stopping 监听，正常 Driver 在该同步前沿完成后才进入清理，多线程也遵守该屏障。自身未提交的启动使用 cancellation，不依赖候选监听公开。',
       'graceful_retirement.rs|hot_swap.rs|internal_plugin.rs', '无界或不配合的原生工作不会被安全抢占；宿主预算/Worker 隔离负责强制终止。')

review('FiberHandle::retire',
       'dispose 立即取消；retire 关闭入口、排空 lease/事件后取消任务并清理；可升级到取消，不能降级。request 仅请求，retire/report await 共享终态。 InternalPlugin 在登记后、首次接受停止和移除后同步派发通知前沿；不能否决生命周期。直接 dispose 先使取消信号可读，再执行 Stopping 监听，正常 Driver 在该同步前沿完成后才进入清理，多线程也遵守该屏障。自身未提交的启动使用 cancellation，不依赖候选监听公开。 使用统一的实际等待顺序；emit_now 的异步回调从首次轮询起建立独立调用链，已经返回的发送方不再算等待祖先。',
       'graceful_retirement.rs|hot_swap.rs|internal_plugin.rs|event_detach.rs', '无界或不配合的原生工作不会被安全抢占；宿主预算/Worker 隔离负责强制终止。')

review('FiberHandle::dispose_report',
       'dispose 立即取消；retire 关闭入口、排空 lease/事件后取消任务并清理；可升级到取消，不能降级。request 仅请求，retire/report await 共享终态。',
       'graceful_retirement.rs|hot_swap.rs', '无界或不配合的原生工作不会被安全抢占；宿主预算/Worker 隔离负责强制终止。')

review('Context::query_with|Context::query_sync_with',
       '原生 query 先取得 responder claim，再释放锁后调用接受谓词，Some(false) 可作为回答；同步入口不轮询异步 responder。适配器用谓词表达 TS bail 值域。 发送前检查见 on_dispatch；Context 正常调用先检查再选择监听，显式快照保留创建时选择的监听和检查。 普通 plugin 的监听和检查在注册时公开。显式候选的事务模式下，本次运行自己的 Context 可使用尚未公开的项，其他运行看不到；高级宿主可选用 publish_events 改为即时公开。提交时按注册编号去重，已消费 once 不会恢复，移除候选也会释放旧快照捕获的回调。',
       'events_compatibility.rs|dispatch_policy.rs|staged_events.rs|unit/event/local_publication.rs', '')

review('EventDispatch::query_with|EventDispatch::query_sync_with',
       '原生 query 先取得 responder claim，再释放锁后调用接受谓词，Some(false) 可作为回答；同步入口不轮询异步 responder。适配器用谓词表达 TS bail 值域。 发送前检查见 on_dispatch；Context 正常调用先检查再选择监听，显式快照保留创建时选择的监听和检查。',
       'events_compatibility.rs|dispatch_policy.rs|event_invocation.rs', '')

review('UpdateVeto::snapshot|UpdateVeto::reason|UpdateOutcome::snapshot|UpdateOutcome::into_committed',
       'Committed 与 Vetoed 显式区分；保留否决原因及快照。提交后错误含 revision；命令提交后通道丢失报告 OutcomeUnknown，不能假定没有提交。',
       'configuration_live.rs|lifecycle/configuration.rs|lifecycle/shutdown.rs', '')

review('sdk::SlotChange::revision|sdk::SlotChange::active|sdk::SlotChange::retiring|sdk::SlotStatus::revision|sdk::SlotStatus::active|sdk::SlotStatus::retiring|sdk::SlotStatus::is_closing',
       '只读换版结果及单槽状态；保存活跃与退役本次运行，不暴露可变路由。',
       'hot_swap.rs', '')

review('sdk::ServiceSlot::new|sdk::ServiceSlot::owned|sdk::ServiceSlot::status|sdk::ServiceSlot::lease|sdk::ServiceSlot::replace|sdk::ServiceSlot::disable|sdk::ServiceSlot::close',
       '候选在私有 service realm 准备；Active/可用性检查后 revision CAS 切路由。失败或候选 Future 取消请求回滚；新调用取得新 lease，旧调用随原来的这次运行排空；owned 登记父子屏障；close 同时取消并排空已发布、正在启动及已拒绝但尚未完成清理的候选。',
       'hot_swap.rs|graceful_retirement.rs', '只原子切换一个 Service；不负责代码包信任、任意多个服务事务、下载或 Rust 动态库 ABI。')

review('ListenerInfo::registration|ListenerInfo::owner|ListenerInfo::event_scope|ListenerInfo::kind|ListenerInfo::priority|ListenerInfo::is_once|ListenerInfo::is_prepend',
       '只读快照元数据，不获取回调执行权；EventScope=None 表示全局，身份绑定精确 registration。',
       'event_selection.rs', '')

review('EventDispatch::listeners',
       '从已排序快照枚举元数据、释放锁后调用谓词；panic 转为 SelectionError，筛选结果复用原来的注册记录，不能恢复已退休/已消费监听。',
       'event_selection.rs|event_invocation.rs', '这是类型化注册快照选择，不自动绑定 JS receiver/任意 this 或注册控制钩子。')

review('EventDispatch::filter',
       '与另一类快照共用筛选及谓词 panic 处理；保留各自的晚准入或预保留规则。从已排序快照枚举元数据、释放锁后调用谓词；panic 转为 SelectionError，筛选结果复用原来的注册记录，不能恢复已退休/已消费监听。 发送前检查见 on_dispatch；Context 正常调用先检查再选择监听，显式快照保留创建时选择的监听和检查。 ListenerInfo::context 可读取每个派生注册位置的扩展值和服务位置。',
       'event_selection.rs|dispatch_policy.rs|event_context.rs|event_invocation.rs', '这是类型化注册快照选择，不自动绑定 JS receiver/任意 this 或注册控制钩子。')

review('RegistryView::remove_plugins',
       '按 Rust 类型选择实例，批次接收操作前拒绝递归；先全部请求停止再等待，避免 provider 先于 consumer 的顺序等待死锁；逐实例保留身份和结果。',
       'registry_removal.rs', '')

review('RegistryView::plugin_groups|FiberHandle::plugin_identity',
       '按不可变的 PluginIdentity 枚举全部插件定义及其实例。复制注册表成员后释放内部锁，再分组；按各组当前最小实例编号排序，包含等待依赖、失败和正在退出的实例。句柄在退出后仍可读取原定义身份。',
       'registry_groups.rs', '成员列表是快照，句柄状态仍可变化；最早实例退出后，下次查询可能调整组顺序，不是 JS Map 的定义插入顺序。保存分组不延后已登记的清理，但会保留控制句柄。身份不作为包 ID 持久化。')

review('PluginRunContext::provide_for',
       '每个使用方分别运行同步检查；检查 Context 带有该插件身份、扩展值和声明的依赖配置。先释放框架锁，并用服务读取保护等待检查结束；panic 拒绝注入。提交前复核服务值和通知版本，拒绝旧结果。refresh 后结果未变时不重启插件。',
       'consumer_availability.rs', '这是依赖装配条件，不是进程内代码的安全隔离；宿主反射查询独立于此条件。外部状态变化需要 refresh，不执行 JS Symbol 或自动改写 this。')

review('loader::GroupSpec::new|loader::GroupSpec::disabled|loader::GroupSpec::scoped|loader::GroupSpec::place|loader::GroupSpec::map_config|loader::LoadPlanBuilder::add_group_with|loader::LoadPlanBuilder::set_group',
       '与动态分组共用位置校验及视图派生；配置映射和错误所属组保持原规则。分组继承禁用状态、共享事件范围和服务位置；配置按外层到内层转换，只改变本次执行值，不要求 Clone。禁用项跳过转换和解析；转换错误或 panic 标明所属组，不中断后续项。',
       'loader_groups.rs', '分组是静态装配选项，不是独立运行的插件；尚无运行中修改配置树或 JS 表达式求值。')

review('loader::LoadPlanBuilder::include|loader::IncludedPlan::root|loader::IncludedPlan::entry|loader::IncludedPlan::group',
       '消耗另一份 builder，保持完整分组、选项和插入顺序；新计划重新分配全部编号，并返回旧新编号查询。验证父组后才修改目标计划。',
       'loader_groups.rs', '不直接读取 include 文件，不自动解析模块，不复制已运行的插件。')

review('loader::LiveLoader::owned|loader::LiveLoader::get|loader::LiveLoader::entries',
       '集合由一个父 PluginRunContext 负责。修改任务使用原生等待检查，读取时先复制访问记录再取 Fiber 状态，不在锁内执行用户逻辑。配置的启用状态与 Active/Pending/Failed 状态分别展示；列表按 key 排序。',
       'loader_live.rs', '分组和顺序由专门接口管理；配置文件仍未统一提供。')

review('loader::LiveLocation::root|loader::LiveLocation::in_group|loader::LiveLocation::at',
       '目的位置属于当前加载器，保存父组 key 与兄弟中的位置；超出长度时追加。实际修改时再检查分组是否存在。',
       'loader_live_tree.rs', 'key 按当前加载器解释，不是跨加载器的分组控制句柄。')

review('loader::LiveGroupSpec::new|loader::LiveGroupSpec::disabled|loader::LiveGroupSpec::scoped|loader::LiveGroupSpec::place',
       '默认启用、继承事件范围和服务位置；可新建共享事件范围及覆盖服务位置。提交配置或移动前检查重复设置、服务类型与运行时来源。配置变化为后代生成新的视图；普通启停保留已有视图。',
       'loader_live_tree.rs', '没有 JavaScript 表达式执行或服务变化后的自动条件计算；配置与位置改变会重启受影响的实际插件。')

review('loader::LiveLoader::get_group|loader::LiveLoader::groups|loader::LiveLoader::root_children|loader::LiveLoader::group_context',
       '读取同一已发布配置中的快照。分组按 key 枚举，子节点保留显式排列；自己的启用设置与祖先作用后的设置分列。group_context 返回已发布视图，用于读取服务和按分组发送事件；不能从中恢复资源登记权。',
       'loader_live_tree.rs', '分组是配置节点，由创建加载器的 PluginRunContext 最终负责后代清理；不是额外的运行实例。多次读取不是同一时刻的整体事务。')

review('loader::LiveLoader::insert_at|loader::LiveLoader::insert_group',
       '新增前检查 key、同名节点与父组，按目的位置插入；分组与插件共享 key 范围。祖先停用时保存配置和自身启用设置，不启动实际插件。',
       'loader_live_tree.rs|loader_live.rs', '动态加载项异构但仍使用已准备 Rust 插件；不导入新的原生代码或读取配置文件。')

review('loader::LiveLoader::set_group_enabled|loader::LiveLoader::configure_group|loader::LiveLoader::move_group|loader::LiveLoader::remove_group|loader::LiveLoader::move_entry',
       '在同一修改队列中检查修订、目标组和父子环；所有继承视图先检查再提交配置。同组重排不执行生命周期操作；跨组或配置变化重启后代，保留原插件定义和准备配置。先通知全部受影响成员停止，再逐项清理及启动，保留每项错误和清理报告。结果未知要求确认，未确认完成时保留分组以便继续处理。',
       'loader_live_tree.rs', '批量修改不是整体事务，必须检查每项 error、cleanup 和实际 Fiber 状态；清理失败仍可删除已经停止的配置。跨组重启更换实例编号；尚不支持跨加载器或文件树移动，也没有条件表达式或配置回写。')

review('loader::LiveLoader::insert|loader::LiveLoader::enable|loader::LiveLoader::disable|loader::LiveLoader::remove|loader::LiveLoader::restart|loader::LiveLoader::close',
       '请求的命令与回执在同一入口创建；递归判定仍先于关闭检查，错误优先级不变。父插件拥有实际子插件。工作任务按接收顺序修改，跨 await 不持锁；取消调用者等待不撤销已接收的操作。入队前的递归拒绝和入队后结果未知分别返回。重启或停止等待中断会推进修订并要求确认；删除再同名创建也不能接收旧请求。禁用保存已准备配置，重新启用保留定义身份；close 先请求全部停止再等待，并逐项报告清理失败。',
       'loader_live.rs', 'disable/remove/close 请求立即停止，运行中配置更新沿用 Fiber 规则；需要旧调用完成后退出或先准备新版再切路由时使用 ServiceSlot。实例快照可能是 Pending/Failed，不能把返回句柄当作启动健康。')

review('loader::LiveLoader::prepare_update|loader::LiveLoader::update_prepared|loader::LiveLoader::refresh',
       '准备过程同步调用原插件校验，原始 Rc 等非 Send 配置不进入工作任务。候选绑定加载器、key、修订及原生 Fiber 配置修订；拒绝跨加载器、类型错误和旧候选。拒绝更新不修改保存配置；已提交后错误与结果未知分开处理，未知结果要求 refresh 后再准备新候选。',
       'loader_live.rs', '已验证校验失败、否决、竞争、禁用配置、依赖等待和取消等待；从自身事件回调请求更新、重启和停用，分别复现结果未知后确认与恢复。入队前拒绝、入队后中断及丢失回复另有 5 个单元测试。目录反射直接修改同一 Fiber 不属于此控制器的配置管理约定；执行器已经停止时，refresh 仍可报错，不能自动推断已提交。')

review('PluginRunContext::on_dispatch',
       '四类检查共用回调存储、登记准入和资源撤销；指定事件和通用检查共用筛选实现，保留各自请求类型及索引。先判断旧检查能否取得调用资格，再判断递归；已撤销和 once 已消费的检查不阻止重入，仍有效的递归检查拒绝。按事件类型登记发送前的同步检查，可读取调用方、发送方式和参数，并明确替换参数。先释放内部锁；错误、panic 和递归分别返回。检查遵守作用范围、优先级、once、原子发布和卸载等待。正常 Context 调用在检查后选择监听，旧 EventDispatch 保留原来的监听和检查快照。 普通 plugin 的监听和检查在注册时公开。显式候选的事务模式下，本次运行自己的 Context 可使用尚未公开的项，其他运行看不到；高级宿主可选用 publish_events 改为即时公开。提交时按注册编号去重，已消费 once 不会恢复，移除候选也会释放旧快照捕获的回调。',
       'dispatch_policy.rs|request_identity.rs|revoked_checks.rs|staged_events.rs|unit/event/local_publication.rs', '调用方和路由只读；返回其他调用保存的请求会被拒绝。不复制 JS 任意 this 或可变参数数组。')

review('DispatchRequest::context|DispatchRequest::routing|DispatchRequest::mode|DispatchRequest::args|DispatchRequest::with_args',
       '先判断旧检查能否取得调用资格，再判断递归；已撤销和 once 已消费的检查不阻止重入，仍有效的递归检查拒绝。按事件类型登记发送前的同步检查，可读取调用方、发送方式和参数，并明确替换参数。先释放内部锁；错误、panic 和递归分别返回。检查遵守作用范围、优先级、once、原子发布和卸载等待。正常 Context 调用在检查后选择监听，旧 EventDispatch 保留原来的监听和检查快照。',
       'dispatch_policy.rs|request_identity.rs|revoked_checks.rs', '调用方和路由只读；返回其他调用保存的请求会被拒绝。不复制 JS 任意 this 或可变参数数组。')

review('PluginRunContext::on_any_dispatch',
       '四类检查共用回调存储、登记准入和资源撤销；指定事件和通用检查共用筛选实现，保留各自请求类型及索引。先判断旧检查能否取得调用资格，再判断递归；已撤销和 once 已消费的检查不阻止重入，仍有效的递归检查拒绝。单个检查可以接收所有事件。按 Rust 类型读取和替换参数，替换时保持原事件、参数类型和调用身份。与指定事件的检查一起排序，遵守一次执行、作用范围、发布和退出等待；不会占用用户事件名称。 普通 plugin 的监听和检查在注册时公开。显式候选的事务模式下，本次运行自己的 Context 可使用尚未公开的项，其他运行看不到；高级宿主可选用 publish_events 改为即时公开。提交时按注册编号去重，已消费 once 不会恢复，移除候选也会释放旧快照捕获的回调。',
       'any_dispatch_policy.rs|revoked_checks.rs|internal_dispatch.rs|staged_events.rs|unit/event/local_publication.rs', '只有主动使用这个通用检查时才封装参数；仍需要明确写出要处理的 Rust 参数类型。固定 DSH 的沙箱切换否决通过 on_any_dispatch 结合绑定的 dispatch 在业务提交前执行，按实际会话身份过滤；这不是同名 JS 元事件协议。')

review('AnyDispatchRequest::event_name|AnyDispatchRequest::is_event|AnyDispatchRequest::context|AnyDispatchRequest::routing|AnyDispatchRequest::mode|AnyDispatchRequest::args|AnyDispatchRequest::with_args',
       '先判断旧检查能否取得调用资格，再判断递归；已撤销和 once 已消费的检查不阻止重入，仍有效的递归检查拒绝。单个检查可以接收所有事件。按 Rust 类型读取和替换参数，替换时保持原事件、参数类型和调用身份。与指定事件的检查一起排序，遵守一次执行、作用范围、发布和退出等待；不会占用用户事件名称。',
       'any_dispatch_policy.rs|revoked_checks.rs|internal_dispatch.rs', '只有主动使用这个通用检查时才封装参数；仍需要明确写出要处理的 Rust 参数类型。固定 DSH 的沙箱切换否决通过 on_any_dispatch 结合绑定的 dispatch 在业务提交前执行，按实际会话身份过滤；这不是同名 JS 元事件协议。')

review('PluginRunContext::on_any_listen',
       '四类检查共用回调存储、登记准入和资源撤销；指定事件和通用检查共用筛选实现，保留各自请求类型及索引。先判断旧检查能否取得调用资格，再判断递归；已撤销和 once 已消费的检查不阻止重入，仍有效的递归检查拒绝。统一检查普通监听的注册，可以拒绝注册、修改选项，或替换类型正确的回调。不能替换注册者、事件类型和请求身份；单独存储通用检查，不占用用户事件名称。 普通 plugin 的监听和检查在注册时公开。显式候选的事务模式下，本次运行自己的 Context 可使用尚未公开的项，其他运行看不到；高级宿主可选用 publish_events 改为即时公开。提交时按注册编号去重，已消费 once 不会恢复，移除候选也会释放旧快照捕获的回调。 检查现在可 wrap/wrap_async 包装回调并保留返回值、错误及 next；显式异步包装会提升同步回调的执行形态。takeover 返回替代 disposer 后短路后续检查和默认登记；通过 request.owner 保持原调用方的资源归属。允许不同事件的有界转注册，同事件递归仍拒绝。',
       'any_listener_policy.rs|revoked_checks.rs|staged_events.rs|unit/event/local_publication.rs|control_primitives.rs',
       '接管者负责用原 owner 管理替代资源，并按原 options 实现定制注册的 once/scope 规则；框架不另行执行被替换的默认注册。')

review('AnyListenerRegistration::event_name|AnyListenerRegistration::is_event|AnyListenerRegistration::context|AnyListenerRegistration::kind|AnyListenerRegistration::options|AnyListenerRegistration::listener|AnyListenerRegistration::with_options|AnyListenerRegistration::with_listener',
       '先判断旧检查能否取得调用资格，再判断递归；已撤销和 once 已消费的检查不阻止重入，仍有效的递归检查拒绝。统一检查普通监听的注册，可以拒绝注册、修改选项，或替换类型正确的回调。不能替换注册者、事件类型和请求身份；单独存储通用检查，不占用用户事件名称。',
       'any_listener_policy.rs|revoked_checks.rs', '安装检查本身不再触发注册检查，避免无限递归；不执行 TS 返回任意清理函数来接管注册的协议。')

review('DispatchArgumentError::expected_type|DispatchArgumentError::received_type|ListenerReplacementError::expected_type|ListenerReplacementError::received_type',
       '报告原类型和收到的类型名称，保留在 CallbackError 的错误来源中；不格式化事件参数或插件提供的值。',
       'any_dispatch_policy.rs|any_listener_policy.rs', '')

review('ListenerContext::caller_context|ListenerContext::registration_context|ListenerInfo::context',
       '事件回调可读取本次发送方和准确的注册视图，包含派生扩展值、服务位置和原插件访问检查。元数据使用弱引用；保存回调信息不保留执行权，已结束的访问不会变成宿主权限。筛选谓词可以检查每个注册位置自己的扩展值。',
       'event_context.rs|unit/context/weak.rs', '框架内部直接创建、没有 Context 的测试监听返回 None。Context 是进程内访问视图，不是隔离恶意代码的安全边界。')

review('sdk::environment::Environment::from_pairs|sdk::environment::Environment::capture',
       '从明确的键值或当前进程读取不可变快照，拒绝无法表示为 Unicode 的进程值和不合法的键值。不会修改进程环境，Debug 只显示变量数量。',
       'environment.rs', '字符串接口不能表达非 Unicode 的操作系统环境值；捕获失败时返回错误。')

review('sdk::environment::Environment::get|sdk::environment::Environment::contains_key|sdk::environment::Environment::len|sdk::environment::Environment::is_empty|sdk::environment::Environment::iter|sdk::environment::Environment::overlay',
       '只读查询、按键排序迭代或产生覆盖后的新快照，原值不变。变量名按字符串精确匹配，区分大小写。作为类型化服务发布，可以隔离和卸载；iter 可以传给 Command::envs，只影响指定子进程。',
       'environment.rs', '不自动合并 Path 与 PATH，也不提供进程环境访问对象的全部平台行为。')

review('sdk::environment::Environment::expand|sdk::environment::EnvironmentBuilder::new|sdk::environment::EnvironmentBuilder::limits|sdk::environment::EnvironmentBuilder::add_dotenv|sdk::environment::EnvironmentBuilder::finish',
       '采用固定 dotenv 17.4.2 和 dotenv-expand 13 的解析及逐项展开规则。支持引号、换行、注释、空值、覆盖顺序和默认值；进程快照包括空字符串最终优先。限制输入、变量数量、总输出和展开工作量，失败不提交半份输入。',
       'environment.rs', '变量替换按字面字符串执行，不复制 JS String.replace 对 $& 等替换标记的解释；超过限制返回错误，不继续占用资源。解析和展开的双端例子不等于原 TS env 插件端到端通过。')

review('sdk::environment::EnvironmentBuilder::load_dotenv_files',
       '按 .env、.env.local、.env.mode、.env.mode.local 顺序读取，缺失文件跳过；模式不能构造其他路径。编码、权限和读取错误返回原错误来源，整次读取失败时保留原 builder。读取有大小限制。',
       'environment.rs', '这是同步文件读取，适合启动阶段或 spawn_blocking。文件改变后需要显式重建快照并更新服务，不自动监视文件。')

review('PluginRunContext::mount_transferable',
       '新建附属插件并返回不能复制的移交句柄。服务、监听和后台任务仍在同一插件实例内，查看控制句柄不会改变清理责任。普通 mount 复用相同的父子登记，未交付时的取消仍有保护。',
       'plugin_ownership.rs|owned_children.rs|type_contracts.rs', '返回控制句柄不保证插件已经 Active，需要查看 state；Pending 和 Failed 状态不会因移交而重启。')

review('OwnedPlugin::detach|PluginRunContext::adopt_plugin',
       '在清理登记锁内同时转移清理责任和父子退出记录，保留实例编号、本次运行、服务、监听、任务和定义位置。接收失败会归还完整句柄，允许重试；不同 Runtime、已关闭的接收方及父子环会被拒绝。全局父子关系锁也保护并发操作。',
       'plugin_ownership.rs|type_contracts.rs', '移动的是整个附属插件的清理责任，不能从原插件单独取出某个服务、监听或任务。不会改写服务依赖、权限、配置或事件位置。')

review('sdk::validation::ValidationIssue::new|sdk::validation::ValidationIssue::at|sdk::validation::ValidationError::new|sdk::validation::ValidationError::issues|sdk::validation::ValidationError::format_path',
       '保存按顺序排列的配置问题和结构化字段/下标路径，保留重复问题。错误可克隆并可从错误来源取得；点分隔字符串只用于显示，UI 应使用原路径。',
       'config_validation.rs', '不是 JS 跨副本 Symbol 品牌，路径不接收任意 JS 对象。空路径表示根位置；TS 4.0.5 对显式空路径的多余括号不复制。')

review('sdk::validation::ConfigSchema::new|sdk::validation::ConfigSchema::validate|sdk::validation::ConfigSchema::prepare|sdk::validation::ConfigSchema::prepare_update',
       '明确校验并转换原始配置，再交给原插件的 prepare 或 prepare_update。保留插件身份、原始错误和原更新控制；校验失败或 panic 不进入后续准备。输入输出不强加 Send/Clone，真正运行的 Input 继续遵守核心要求。',
       'config_validation.rs', '这是 Rust 类型化校验适配器，不解析 JS StandardSchema 对象，也不选择某一种配置文件或 Schema 库。prepare_update 先校验，再由原接口检查插件类型和关闭状态。')

review('OwnedPlugin::dispose|DetachedPlugin::dispose',
       '显式等待子插件及其资源清理；清理失败由当前所有者报告。丢弃独立句柄会请求清理，丢弃附属句柄仍由父插件负责。取消等待不会取消框架清理，不格式化插件提供的错误。',
       'plugin_ownership.rs', '丢弃句柄不代表清理已完成；宿主停止执行器前仍需显式等待。')

review('FiberHandle::entry',
       'loader feature 下返回该实例所属的 LoaderEntry；在 apply 和状态通知前已绑定，普通子插件继承同一身份，嵌套控制器建立新的条目。直接 spawn 的非 Loader 根实例没有条目。',
       'fiber_entry.rs', '这是类型化加载项关联；不复刻 JS Entry 的可变属性和原型链。')

review('loader::LoaderEntry::key|loader::LoaderEntry::id|loader::LoaderEntry::metadata',
       '读取控制器内编号、带外层拥有者前缀的编号和原始配置/来源/模块快照；配置树在安装前传入元数据，准备后输入仍由 config::<P> 单独读取。身份比较使用对象身份，跨控制器同名条目不相等。',
       'fiber_entry.rs', '')

review('loader::LoaderEntry::snapshot|loader::LoaderEntry::fiber|loader::LoaderEntry::loader|loader::LiveLoader::entry',
       '弱关联运行实例和控制器，不延长其生命周期。当前根实例在 apply 前即可读，普通子插件不覆盖根；启停和分组移动重建实例时更新根关联。查询和升级控制器校验相同条目身份，移除后旧句柄不能重新取得同名新条目的控制器。',
       'fiber_entry.rs', '显式移除后重新安装属于新条目，即使编号相同；树替换和跨控制器移动遵循这条规则。')

review('loader::LiveLoader::with_entry_metadata',
       '为下一次 insert 附加原始选项、配置源文件和模块快照；插入前验证是相同编号的插件节点，失败不执行插件。元数据在启动和子插件继承时已可见，不持有控制器/实例强引用。',
       'fiber_entry.rs|loader_configuration.rs', '')

review('loader::__runtime_identity',
       '返回当前实际 Core 库中静态锚点的地址。外层 Loader 在调用原生 Rust 工厂前确认它与宿主使用同一个 Core；不是插件作者接口。',
       '', '仅用于同一工具链和实际宿主产物的受信任原生模块，不是稳定 ABI，也不提供进程隔离。')

rules['loader::__runtime_identity']['verification'] = ['crates/cordis/cordis-loader/tests/plugin.rs', 'crates/cordis/cordis-loader/examples/native_plugin_host.rs']

review('ServiceChange::value',
       '读取通知时捕获的类型化值；撤回为 None，旧记录不随后续 set 改变。Realm 精确筛选，候选失败不发布。',
       'internal_service.rs', '值是数据快照，不取得调用租约；使用服务方法应重新取得 ServiceRef。')

review('TraceContext::caller|TraceContext::definition|Traceable::context|Traceable::original',
       '分别读取调用位置、定义位置和原始对象；重绑定不嵌套包装，也不修改原对象身份。',
       'traceable.rs', 'original 只供读取原始数据，不提供资源调用结束前不清理资源的保证。定义 Context 不能复活已退出本次运行。')

review('Traceable::new|get_traceable|ServiceRef::trace',
       '普通对象显式建立追踪视图；重绑定保留定义位置。服务视图继承精确发布的调用保护；闲置视图不阻止提供服务的插件退出。',
       'traceable.rs', '不自动解释任意 JS tracker、原型、associate 和 noShadow 描述符；定义位置由调用者明确传入。')

review('Traceable::call|Traceable::call_async|Traceable::map',
       '检查调用方及原依赖访问本次运行，重绑定不能复活旧服务句柄；服务视图在同步/异步调用期间固定发布资源。map 将嵌套属性或返回对象继续绑定，两种 Context 在并发调用间互不污染。',
       'traceable.rs', '通过类型化回调选择属性、getter/setter 和方法；对象内部共享状态由业务同步。')

review('loader::PluginModule::new|loader::PreparedModule::install',
       '以宿主提供的 Rust 工厂把 JSON 原始配置反序列化为原插件配置，准备成功后通过原 LiveLoader 安装/更新；准备失败不提交旧输入，工厂 panic 转为错误。',
       'loader_config_tree.rs|loader_installation_contract.rs', '宿主负责提供机器码；不是 Node/浏览器的模块执行器。安装成功仍需查看 Pending/Failed 等实例状态。')

review('loader::PluginModule::prepare|loader::PluginModule::update',
       '以宿主提供的 Rust 工厂把 JSON 原始配置反序列化为原插件配置，准备成功后通过原 LiveLoader 安装/更新；准备失败不提交旧输入，工厂 panic 转为错误。',
       'loader_config_tree.rs', '宿主负责提供机器码；不是 Node/浏览器的模块执行器。安装成功仍需查看 Pending/Failed 等实例状态。')

review('loader::ModuleExports::unwrap_exports|loader::ModuleCatalog::register|loader::ModuleCatalog::alias|loader::ModuleCatalog::import|loader::ModuleCatalog::builtins',
       '具名和内置模块拒绝重复/空名称，别名共享导出。同步 import 读取已加载对象；异步 import_from 调用宿主解析与执行协议。失效后可重新登记，旧对象不被原地改写。',
       'loader_config_tree.rs|loader_modules.rs', 'Rust 显式默认导出和命名空间，不猜测 JS 对象形态；执行引擎由 ModuleProvider 提供。')

review('loader::ConfigNode::id|loader::ConfigTree::root|loader::ConfigTree::store|loader::ConfigTree::create|loader::ConfigTree::remove|loader::ConfigTree::replace',
       '保存有顺序的原始配置树，支持分组、查找、插入、替换和删除。编辑先验证唯一 ID、父分组、模块名及深度，再提交新树，非法编辑保留旧树。',
       'loader_config_tree.rs', '这是期望配置文档，编辑不自动更改正在执行的 LiveLoader；运行时管理继续通过类型化控制器。')

review('loader::ConfigTree::load|loader::ConfigTree::save|loader::ConfigTree::apply',
       '读取版本化 JSON 并验证；基础 save 显式覆盖文件。快照 apply 先准备已登记模块，再构建父插件的本次运行拥有的运行树；失败或取消回收未交付控制器。include 展开为独立编号分组。',
       'loader_config_tree.rs|loader_configuration.rs', '需要来源、保存冲突检查及运行协调时使用 ConfigDocument/TreeLoader；文件格式是原生 JSON，运行实例状态须另行检查。')

review('loader::ConfigTree::include|loader::ConfigTree::includes',
       '记录有序文件 include，验证非空来源和全局唯一 ID，展开后继承分组停用状态。',
       'loader_configuration.rs', '')

review('loader::PreparedModule::new',
       '宿主把实际执行模块返回的准备结果适配到原 LiveLoader，保留位置、停用状态及原 Plugin 生命周期；原生动态宿主使用同一个 PreparedModule。',
       '', '自定义可执行模块的更新通过 TreeLoader 准备替换；不引入第二个 Plugin trait 或稳定 Rust ABI。')

rules['loader::PreparedModule::new']['verification'] = ['crates/cordis/cordis-rs/tests/loader_modules.rs', 'crates/cordis/cordis-loader/examples/native_plugin_host.rs']

review('loader::PluginModule::from_factory',
       '宿主把实际执行模块返回的准备结果适配到原 LiveLoader，保留位置、停用状态及原 Plugin 生命周期；原生动态宿主使用同一个 PreparedModule。',
       '', '自定义可执行模块的更新通过 TreeLoader 准备替换；不引入第二个 Plugin trait 或稳定 Rust ABI。')

rules['loader::PluginModule::from_factory']['verification'] = ['crates/cordis/cordis-rs/tests/loader_modules.rs', 'crates/cordis/cordis-loader/examples/native_plugin_host.rs', 'crates/cordis/cordis-rs/tests/loader_installation_contract.rs']

review('loader::ModuleRequest::new|loader::ModuleRequest::in_namespace|loader::ModuleProvider::resolve|loader::ModuleProvider::load',
       '显式传递说明符、解析基目录和命名空间；宿主返回规范身份、代码/包清单来源、真实导出及依赖/重导出边。解析或执行 panic 转为导入错误；回调在目录释放锁后执行。',
       'loader_modules.rs', '本机宿主执行匹配构建的 Rust 模块；其他宿主实现同一 provider 协议，不由内核执行任意 JavaScript。')

review('loader::ModuleCatalog::with_provider|loader::ModuleCatalog::register_definition|loader::ModuleCatalog::resolve_sync|loader::ModuleCatalog::import_from',
       '同步解析与异步执行分开，规范身份和命名空间共同索引缓存；并发导入共享一次执行，补全传递依赖并处理图中的环，递归 provider 等待被拒绝。导入期间失效拒绝旧结果回写；失败导入移除对应等待缓存，修正源码后可重试。',
       'loader_modules.rs', '')

review('loader::ModuleCatalog::graph|loader::ModuleCatalog::affected|loader::ModuleCatalog::invalidate',
       '返回带来源、包清单和修订的模块图；按依赖及重导出反向闭包失效，在同一锁边界确定删除集合，其他命名空间不受影响。旧导出和被移除未来在释放锁后释放。',
       'loader_modules.rs', '')

review('loader::ConfigDocument::load|loader::ConfigDocument::from_tree|loader::ConfigDocument::tree|loader::ConfigDocument::source|loader::ConfigDocument::module_request',
       '递归读取原生 JSON 配置，保留文件身份和解析基目录；检测 include 环、深度、ID 冲突。展开采用前缀稳定编号，来源定位与模块命名空间一同交给解析器，错误包含源文件与 JSON 位置。',
       'loader_configuration.rs', '')

review('loader::ConfigDocument::dirty|loader::ConfigDocument::changed|loader::ConfigDocument::refresh',
       '区分未保存的内存编辑与外部文件变化；有未保存编辑时拒绝覆盖式刷新，读取或解析失败保留原文档和运行树。已加载的树可独立于之后的文件删除继续读取。',
       'loader_configuration.rs', '')

review('loader::ConfigDocument::create|loader::ConfigDocument::replace|loader::ConfigDocument::remove|loader::ConfigDocument::set_enabled|loader::ConfigDocument::move_entry',
       '根据稳定编号把编辑路由到所属源文档，支持 include 启停和删除、分组、源文件之间移动及原始配置；候选先验证后替换，失效目标不提交源删除。',
       'loader_configuration.rs|loader_review_regressions.rs', '跨源移动会保留命名空间并锚定相对模块；由显式宿主元数据表达身份，不提供 ESM live binding。')

review('loader::ConfigDocument::save|loader::ConfigDocument::save_as',
       '在共同的目录锁内检查已读文件内容，拒绝已发生的外部修改和已有 save_as 目标；save_as 同时保存 include 的未提交编辑。只改写变化的源文件，未改文件保留原字节；替换保留原文件权限，Windows 写入前复制原 DACL。逐文件临时写入/同步/替换，后续写失败尝试恢复前面文件。',
       'loader_configuration.rs', '目录锁只协调参与协议的 Cordis 写入方；任意外部编辑器仍可能并发改写。这是 JSON 文档的乐观冲突检查与补偿，不是文件系统级跨文件原子事务，不支持 YAML 语法或保留其注释。')

review('loader::TreeLoader::owned|loader::TreeLoader::snapshot|loader::TreeLoader::root|loader::TreeLoader::store|loader::TreeLoader::live',
       '父插件的本次运行拥有专用树 owner 和命令任务；公开原始期望树、修订、脏状态、错误及真实实例。加载项编号与 Fiber 生命周期分离；只读快照不恢复关闭后的控制权。',
       'loader_configuration.rs', '')

review('loader::TreeLoader::apply|loader::TreeLoader::load|loader::TreeLoader::create|loader::TreeLoader::replace|loader::TreeLoader::remove|loader::TreeLoader::set_enabled',
       '串行接受配置命令，拒绝旧修订，先完成全部解析和准备。未改根单元保留实例；变化单元清理后装配候选，启动失败尝试按旧模块和原配置恢复，并报告恢复错误。取消调用方等待不撤销已接收编辑。',
       'loader_configuration.rs', '同一分组是重建单元；回滚会重建已停止的实例，不能撤销插件已经产生的外部副作用。')

review('loader::TreeLoader::move_entry|loader::TreeLoader::transfer_to',
       '移动文档来源或控制器时保留原配置及规范模块身份；目标拒绝时恢复源树，跨控制器循环等待由等待图拒绝；目标成功后源 owner 不再负责该实例。',
       'loader_configuration.rs', '跨控制器通过清理和重新装配交接，不承诺保留原 Fiber ID。')

review('loader::TreeLoader::refresh|loader::TreeLoader::reload_modules|loader::TreeLoader::save|loader::TreeLoader::settle',
       '明确区分重新协调、模块依赖闭包失效、持久保存及先前命令确认；未保存与外部修改冲突不覆盖用户数据，模块变化按保存的原始配置重新准备。',
       'loader_configuration.rs', '')

review('loader::TreeLoader::watch|loader::TreeLoader::close',
       '本次运行拥有的轮询任务检查配置、源码与包清单内容，解析后交给同一串行协调器；重复内容不重启，错误保留运行版本。关闭先停止树 owner，能中断等待 apply 的插入，父插件的本次运行结束后不再启动新实例。',
       'loader_configuration.rs|loader_config_tree.rs', '')

review('loader::ConfigTreePlugin::new',
       '通过原 Plugin 声明依赖，在首次 transform 前按精确声明位置预订阅独立值变化；初始化期间 set-only 或 refresh 不遗漏，同一目标树去重。本次运行拥有的单任务串行协调，transform panic 后仍可处理后续通知；Native 依赖 set/remount 规则未改变。保留原始输入并发布实际 TreeLoader/LiveLoader。',
       'loader_configuration.rs|loader_review_regressions.rs', '以类型化回调表达条件，不执行 JS 表达式字符串；此处 Rust 回归不等于全部 TS Loader 语义证明。')

review('Context::notify_serial',
       '选择监听后释放内部锁，按顺序等待通知回调完成。回调创建、轮询、参数复制和析构发生 panic 时转为错误，并汇总失败。 发送前检查见 on_dispatch；Context 正常调用先检查再选择监听，显式快照保留创建时选择的监听和检查。 普通 plugin 的监听和检查在注册时公开。显式候选的事务模式下，本次运行自己的 Context 可使用尚未公开的项，其他运行看不到；高级宿主可选用 publish_events 改为即时公开。提交时按注册编号去重，已消费 once 不会恢复，移除候选也会释放旧快照捕获的回调。',
       'unit/event/tests.rs|unit/event/tests/dispatch_isolation.rs|dispatch_policy.rs|staged_events.rs|unit/event/local_publication.rs', 'TS emit 不等待 Promise 完成；需要相近的立即通知行为时看 emit_now。当前入口的完成和报错时点不同。')

review('Context::select',
       '检查事件类型和范围后取得监听快照；释放内部锁后排序并执行。TargetAndAncestors 向目标和父级选择，Subtree 向目标和后代选择，两者都包含全局监听并检查范围来源。已失效或已执行过的 once 不会再次执行。 发送前检查见 on_dispatch；Context 正常调用先检查再选择监听，显式快照保留创建时选择的监听和检查。 普通 plugin 的监听和检查在注册时公开。显式候选的事务模式下，本次运行自己的 Context 可使用尚未公开的项，其他运行看不到；高级宿主可选用 publish_events 改为即时公开。提交时按注册编号去重，已消费 once 不会恢复，移除候选也会释放旧快照捕获的回调。',
       'events_compatibility.rs|unit/event/tests.rs|event_subtree.rs|dispatch_policy.rs|staged_events.rs|unit/event/local_publication.rs', '快照长度不随退出自动变化，可以用 filter 筛选注册信息。发送检查由 on_dispatch/on_any_dispatch 提供；不接收外部 JS 回调数组，各调用方式只处理对应角色。')

review('FiberHandle::settle',
       '先订阅变化，再检查状态，避免漏掉更新。ready 等待当前生命周期操作结束；wait_state 等待更新的修订或最终结束，并检测循环等待。 使用统一的实际等待顺序；emit_now 的异步回调从首次轮询起建立独立调用链，已经返回的发送方不再算等待祖先。',
       'lifecycle.rs|lifecycle/configuration.rs|event_detach.rs', '失败或等待依赖时通常返回 Ok 和状态快照，不像 TS await 那样抛启动错误。wait_state 不会主动启动新的生命周期操作。')

review('Context::dispatch',
       '先执行发送检查，再捕获排序后的回调、检查后参数与 owner 保留；filter 在释放锁后按注册元数据筛选并释放未选项。调用不重做检查；撤销之后已捕获项仍执行，未调用而丢弃不消费 once。',
       'ts_primitives.rs|admitted_notifications.rs', '快照为单次消费的类型化对象，不是任意 JS 回调数组。短时持有；等待捕获 owner 退出会等待自身。模式在准备时固定，错误调用返回 WrongMode。')

review('Dispatch::args|Dispatch::listeners|Dispatch::len|Dispatch::is_empty|Dispatch::filter',
       '与另一类快照共用筛选及谓词 panic 处理；保留各自的晚准入或预保留规则。先执行发送检查，再捕获排序后的回调、检查后参数与 owner 保留；filter 在释放锁后按注册元数据筛选并释放未选项。调用不重做检查；撤销之后已捕获项仍执行，未调用而丢弃不消费 once。',
       'ts_primitives.rs|admitted_notifications.rs|event_invocation.rs', '快照为单次消费的类型化对象，不是任意 JS 回调数组。短时持有；等待捕获 owner 退出会等待自身。模式在准备时固定，错误调用返回 WrongMode。')

review('PluginRunContext::on|PluginRunContext::once',
       '同一个 on 入口注册普通同步、异步或带 next 的监听，once 复用相同登记/撤销责任。普通监听参与 emit/parallel/serial/bail；通知忽略返回值，waterfall 的普通返回值可短路。 普通 plugin 注册即公开；显式候选装配默认在 apply 提交后公开，也可由高级宿主选用即时公开；两种方式均绑定原 owner 清理。只传 Listener；默认选项由框架补齐，定制设置写在 listener.options(options)，once 保留其余设置并强制单次。',
       'ts_primitives.rs|author_primitives.rs', '回调类型显式区分同步、异步和 middleware。bail 用 BailResult 区分同步值与已经启动的 Promise；middleware 使用 waterfall。')

review('Listener::new|Listener::sync',
       '同一个 on 入口注册普通同步、异步或带 next 的监听，once 复用相同登记/撤销责任。普通监听参与 emit/parallel/serial/bail；通知忽略返回值，waterfall 的普通返回值可短路。',
       'ts_primitives.rs', '回调类型显式区分同步、异步和 middleware。bail 用 BailResult 区分同步值与已经启动的 Promise；middleware 使用 waterfall。')

review('Context::emit',
       '同步调用按序执行，失败停止后续；异步监听在返回前首次轮询，挂起尾部由框架继续调度，失败写入日志。绑定快照使调用中撤销不跳过已捕获项；once 在实际调用时消费。返回值仅忽略，不按 responder/observer 区分普通回调。 常用调用只传事件参数，默认 Broadcast；需要定向时从 with_event_routing 派生视图。',
       'ts_primitives.rs|admitted_notifications.rs|event_invocation.rs', '带 next 的监听只能用于 waterfall；不支持组合显式报错。panic 作为 Rust 错误隔离；后台错误经诊断记录，不从同步 Result 返回。')

review('Dispatch::emit',
       '同步调用按序执行，失败停止后续；异步监听在返回前首次轮询，挂起尾部由框架继续调度，失败写入日志。绑定快照使调用中撤销不跳过已捕获项；once 在实际调用时消费。返回值仅忽略，不按 responder/observer 区分普通回调。',
       'ts_primitives.rs|admitted_notifications.rs|event_invocation.rs', '带 next 的监听只能用于 waterfall；不支持组合显式报错。panic 作为 Rust 错误隔离；后台错误经诊断记录，不从同步 Result 返回。')

review('Context::parallel',
       '调用即推进同一批已绑定监听，挂起尾部由框架继续；放弃等待不取消已开始的工作。等待全部完成后按注册顺序聚合错误，早期失败不跳过其余监听。返回值忽略，绑定对象保持真实 owner 直至回调完成。 常用调用只传事件参数，默认 Broadcast；需要定向时从 with_event_routing 派生视图。',
       'ts_primitives.rs|event_invocation.rs', '并发 Future 不保证多 CPU 并行；middleware 使用 waterfall。')

review('Dispatch::parallel',
       '调用即推进同一批已绑定监听，挂起尾部由框架继续；放弃等待不取消已开始的工作。等待全部完成后按注册顺序聚合错误，早期失败不跳过其余监听。返回值忽略，绑定对象保持真实 owner 直至回调完成。',
       'ts_primitives.rs|event_invocation.rs', '并发 Future 不保证多 CPU 并行；middleware 使用 waterfall。')

review('Context::bail',
       'serial 调用即执行第一回调，后续经 FIFO 反应队列等待，包括同步回调的 await；bail 同步扫描，遇到第一个异步监听即返回已启动 Promise，后续监听不执行，Promise 最终解析为 false/None 也不恢复扫描。同步 false、None 和 unit 继续，0、空字符串、NaN 终止。短路时未调用的 once 不消费；丢弃等待不会取消后台续链，后续 once 仍可能执行。 常用调用只传事件参数，默认 Broadcast；需要定向时从 with_event_routing 派生视图。',
       'ts_primitives.rs|events_compatibility.rs|async_primitives.rs|event_invocation.rs', 'BailResult 表达值/Promise，调用时同步错误在外层 Result，异步拒绝在 await 结果；丢弃等待不取消工作。对象结果用 Bail::Return；query 的 Some(false) 规则作为高级扩展保留。任意用户 Future 内部 Ready await 需要源码位置显式 yield。')

review('Dispatch::bail',
       'serial 调用即执行第一回调，后续经 FIFO 反应队列等待，包括同步回调的 await；bail 同步扫描，遇到第一个异步监听即返回已启动 Promise，后续监听不执行，Promise 最终解析为 false/None 也不恢复扫描。同步 false、None 和 unit 继续，0、空字符串、NaN 终止。短路时未调用的 once 不消费；丢弃等待不会取消后台续链，后续 once 仍可能执行。',
       'ts_primitives.rs|events_compatibility.rs|async_primitives.rs|event_invocation.rs', 'BailResult 表达值/Promise，调用时同步错误在外层 Result，异步拒绝在 await 结果；丢弃等待不取消工作。对象结果用 Bail::Return；query 的 Some(false) 规则作为高级扩展保留。任意用户 Future 内部 Ready await 需要源码位置显式 yield。')

review('Context::serial|Dispatch::serial',
       '调用即启动顺序派发，包括同步回调的 await 也经 FIFO 反应队列推进；遇到明确回答或错误结束。错误通过 await 的 Result 取得。丢弃等待不取消后台续链，后续 once 仍可能执行。',
       'ts_primitives.rs|async_primitives.rs|event_invocation.rs', '同步 false、None 和 unit 继续，0、空字符串和 NaN 终止。')
review('PluginRunContext::provide',
       '在本代次暂存类型化服务，apply 成功后公开；返回唯一的 ServicePublication 修改和移除凭据。初次登记不执行 InternalSet 写入钩子，后续 publication.set 才经同步写入控制链。',
       'ts_primitives.rs|service_bindings.rs|control_primitives.rs', '')
review('OwnedPlugin::child|DetachedPlugin::child',
       '借用既有子插件的 FiberHandle，不创建插件，不移交清理责任，也不恢复唯一移交权。',
       'plugin_ownership.rs|owned_children.rs', '创建并保留移交权使用 mount_transferable；移交使用 detach/adopt_plugin。')
review('ObservationKind::topic',
       '返回这条观察记录所属的 ObservationTopic，不创建订阅、不筛选也不调度回调。',
       'unit/observation/tests.rs', '筛选和订阅使用 ObservationFilter 与 ObservationHub::subscribe。')
review('BailValue::is_bailed',
       'serial 调用即执行第一回调，后续经 FIFO 反应队列等待，包括同步回调的 await；bail 同步扫描，遇到第一个异步监听即返回已启动 Promise，后续监听不执行，Promise 最终解析为 false/None 也不恢复扫描。同步 false、None 和 unit 继续，0、空字符串、NaN 终止。短路时未调用的 once 不消费；丢弃等待不会取消后台续链，后续 once 仍可能执行。',
       'ts_primitives.rs|events_compatibility.rs|async_primitives.rs', 'BailResult 表达值/Promise，调用时同步错误在外层 Result，异步拒绝在 await 结果；丢弃等待不取消工作。对象结果用 Bail::Return；query 的 Some(false) 规则作为高级扩展保留。任意用户 Future 内部 Ready await 需要源码位置显式 yield。')

review('Dispatch::emit_contained',
       '业务通知辅助入口逐监听报告同步和异步失败并继续，报告者 panic 被隔离；发送检查仍在捕获阶段否决整次操作。普通 emit 的同步失败语义不变。',
       'ts_primitives.rs|admitted_notifications.rs|event_invocation.rs', '')

review('Dispatch::waterfall',
       '消费绑定快照并按顺序执行 mapper/middleware，next 拥有剩余续链，run 调用即启动、丢弃等待仍继续。保存与 clone 共享游标，每次消费剩余监听；队列空后可重复调用 terminal，符合固定 4.0.5。普通类型化监听直接返回可短路的结果。',
       'ts_primitives.rs|async_primitives.rs|event_invocation.rs', '老 observer 没有类型化输出，明确报错；可用 Listener::new/sync 和 Option 输出表达 undefined。terminal 使用 Fn + Sync 支持重复调用；DSH Host 的 FnOnce terminal 由适配层保留单次策略。保存续链仍会保留未调用监听的 owner；不要持有它等待这些 owner 退出。')

review('Context::plugin|PluginRunContext::plugin|Context::inject|PluginRunContext::inject',
       '普通挂载接收 Plugin 与原始配置，内部 prepare、保留 Plugin::config_protocol 声明并立即开始安装，监听在 apply 登记时即公开；返回 Future 拥有等待，不借用发起 Context 或 inject 的名字，放弃等待不取消已开始的安装。Context 创建独立实例，PluginRunContext 创建附属实例。inject 组合相同函数插件和类型化依赖，依赖失效后重应用。等待启动会抛出 ActivationFailed，Pending 保留可检查句柄。',
       'ts_primitives.rs|async_primitives.rs|live_events.rs', 'PreparedPlugin/mount/spawn 仍作为高级装配入口保留；不执行 JS 插件。')

review('FiberHandle::ready',
       '等待当前启动或生命周期操作完成；失败返回 ActivationFailed 并保留原始 FiberFailure，Pending 返回快照。管理端需要检查失败快照时使用 settle。',
       'ts_primitives.rs', '')

review('Context::get|PluginRunContext::get',
       '插件 get/lease/service_snapshot 经 InternalGet 同步控制链取得 ServiceRef，根宿主读取不经过钩子。保留调用方与精确发布身份，call/invoke 自动保留提供方资源；provide 返回相同的唯一修改/移除凭据。没有另造服务目录或独立资源 owner。',
       'ts_primitives.rs|service_calls.rs|author_primitives.rs', 'Rust 不能代理任意方法调用语法；通过 call/call_async/invoke 调用。set/refresh/remove 位于 ServicePublication，防止按名称恢复修改权。')

review('Context::extend|PluginRunContext::extend',
       '沿用原 Context 派生轴，分别附加类型化值、分配服务 Realm、加入服务 Intercept；PluginRunContext 派生保留同一资源 owner。新 Realm 由当前 Context 分配并立即选择，不要求作者手动协调编号。',
       'ts_primitives.rs|runtime_interfaces.rs|service_calls.rs|author_primitives.rs', '')

review('Context::isolate|PluginRunContext::isolate|Context::intercept|PluginRunContext::intercept',
       '沿用原 Context 派生轴，分别附加类型化值、分配服务 Realm、加入服务 Intercept；PluginRunContext 派生保留同一资源 owner。新 Realm 由当前 Context 分配并立即选择，不要求作者手动协调编号。',
       'ts_primitives.rs|runtime_interfaces.rs|service_calls.rs', '')

review('PluginRunContext::effect|PluginRunContext::effect_async',
       '立即执行同步 setup 或推进异步 setup 的首次轮询；统一执行器收集返回清理闭包或 Effect 迭代/异步流产出的 disposer。逆序单次清理，迭代失败回滚已有产出；异步流关闭等待在途 next，收回最后产出后停止推进。setup 内另行登记的资源保持独立 Fiber 所有权。effect 返回组可 ready 或直接 await 初始化；effect_async 等待 setup 及流初始化，丢弃等待不取消执行。',
       'ts_primitives.rs|fiber_effect_scope.rs|async_primitives.rs|author_primitives.rs|control_primitives.rs',
       'Rust 用显式 Effect 结果类型表达 iterable/async iterable，不对任意 JS 对象做动态形态识别。后台 setup/stream 要求 Send + static；原本支持本地流的 ResourceGroupExt::collect_async 仍保留。')

review('ConfigValue::new|ConfigValue::from_shared|ConfigValue::get|ConfigValue::same_object|ConfigValue::rust_type',
       '擦除具体插件输入类型但保留真实 Arc 身份；显式按类型读取，类型不匹配返回 None。持有数据不延长 Fiber 运行权限。',
       'config_protocol.rs', '')

review('ConfigValue::with_projection|ConfigValue::projection',
       '作者显式提供只读通用投影；核心不自动序列化任意类型。协议 inspect 必须返回同一个输入 Arc，否则 InvalidProjection。投影为调用时快照。',
       'config_protocol.rs', '')

review('ConfigNext::call',
       '同步且仅一次的配置解析 continuation，在框架释放锁后执行并保留已绑定回调资格。跨线程拒绝；中间件返回后失效。弱引用防止保存未调用 next 时钉住后续 owner。',
       'config_protocol.rs', '当前同线程、单次和回调结束失效是实现选择；与 TS 普通 waterfall 的共享游标及重复 terminal 有差异，见 CORDIS-FU-017。')

review('ConfigRequest::target|ConfigRequest::phase|ConfigRequest::raw|ConfigRequest::current|ConfigRequest::next',
       '提供目标 Fiber、Apply/Update/Preview 阶段、可选原始输入与已提交输入。next 仅在回调期间有效。Apply 不复用旧的已释放 activation；不授予类型之外的动态修改权。',
       'config_protocol.rs', '')

review('ConfigRequest::resources',
       '延迟创建目标 Fiber 本轮拥有的资源组，跨 Fiber 中间件的 activation 在目标退出或重启时释放。失败及否决等待候选资源回滚；Preview 禁止创建资源，解析结束后拒绝迟到登记。',
       'config_protocol.rs', '')

review('PreparedPlugin::with_config_protocol',
       '在现有 Plugin 上显式添加擦除原始配置解析与输入投影回调；沿用同一个插件对象和 prepare，不给普通 Config/Input 强加 Clone/Send/Serialize。prepare、投影和注入重算 panic 均被隔离。更新保留协议与定义身份。',
       'config_protocol.rs', '')

review('PreparedPlugin::with_config_metadata|FiberHandle::config_metadata',
       '作者显式提交可选配置 schema 元数据，供设置表单和工具读取。不是 Rust 字段反射或 JS schema 执行；更新保留，最终载荷退休后不可读取。',
       'config_protocol.rs', '')

review('FiberHandle::effective_config',
       '返回已提交有效输入和作者投影，保留精确输入身份。候选和否决不能改变旧输入；历史投影仍是数据快照。最终退休时 Closing。',
       'config_protocol.rs', '')

review('FiberHandle::resolve_config',
       '无需知道插件 P，通过目标 codec 和所选命名空间的同步中间件快照解析默认值/原始输入。纯预览不提交，不允许活跃 effect；拒绝同目标递归、错误类型和已结束目标。',
       'config_protocol.rs', '')

review('PluginRunContext::on_config',
       '登记可处理其他 Fiber 的同步配置中间件，支持 prepend/优先级/once，复用普通监听的原子发布、命名空间和 owner 排空。next 可被包裹或跳过；返回输入类型必须匹配目标。',
       'config_protocol.rs', '')

review('loader::PluginModule::new_inspectable|loader::PluginModule::new_inspectable_with_metadata',
       '可选 JSON 模块适配，原始 JSON 反序列化到 P::Config，由同一个 P 准备有效输入，再显式序列化投影。可附作者提供的 schema，未选择此适配的普通模块保持原有约束。',
       'config_protocol.rs', '')

review('Context::view|ContextView::id|ContextView::parent|ContextView::owner|ContextView::base_url|ContextView::depth',
       '稳定、只读的 Context 身份及每次派生的精确父链。clone 与相同 Runtime 的 root 保持身份，每个插件本次运行是新视图。元数据不持有 Runtime、扩展或运行授权，停用后仍可用于 Inspector 树。',
       'context_views.rs|listener_inventory.rs', '')

review('BailResult::is_promise|BailResult::into_value',
       '只读区分同步值与已经启动的异步结果；into_value 在 Promise 分支返回原对象，不丢弃 Promise。两种分支均可 await；同步值也保留一次反应队列边界。',
       'async_primitives.rs', '静态枚举表达 TS 的值/Promise 联合类型，不是生命周期协调句柄。')

review('Runtime::run',
       '宿主入口调用即首次轮询，并在同一 Runtime FIFO 反应队列继续执行；丢弃等待不取消已开始的工作，panic 隔离后其他作业仍可运行。插件 apply 与事件回调自动进入此队列。',
       'async_primitives.rs|unit/microtask.rs', '宿主专用入口，不要求普通插件另行调度。任意用户 Future 内部的 Ready await 需在对应源码表达式使用 SDK await_future，空边界用 yield_now；外部 Tokio 任务不自动进入队列，不承诺完整 JS 宏任务调度。')

review('sdk::yield_now',
       '显式让出一次反应边界，首次 poll 即唤醒当前 waker 并返回 Pending，下一次完成。在 Cordis 回调或 Runtime::run 内立即按 FIFO 入队；不采用 Tokio yield 的延后唤醒。',
       'async_primitives.rs', '这是对应 JS await Promise.resolve() 的 Rust SDK 语言辅助函数，没有 TS Cordis 同名基础机制。队列外仍遵循调用方执行器调度。')

review('sdk::await_future',
       '等待 Future/IntoFuture，首次就绪结果补一次反应边界；输入曾返回 Pending 时复用已有唤醒，不额外增加一轮。输入 Future 在交付结果前释放，输出值和错误保持原样。',
       'async_primitives.rs', '不能透视输入 Future 内部的 await；需要相同顺序时应改写相应源码表达式。普通 Rust await 保持 Rust 语义；框架基础机制已有的边界不重复补。')

review('Listener::options',
       '为这份 Listener 设置登记选项并返回自身；未指定时使用默认选项。on/once 从监听读取选项，once 保留 global、prepend 和 priority 并强制单次，不新增另一套登记入口。',
       'ts_primitives.rs|author_primitives.rs', '对应 TS on 的 EventOptions 用途；Rust 用 Listener 构造器与 options 表达可选参数，不支持 JS 变长重载。')

review('Context::with_event_routing|PluginRunContext::with_event_routing',
       '不可变派生本次事件路由，默认广播改为显式选择的 EventRouting；父视图不变，其他派生继续继承该路由。PluginRunContext 保留同一资源 owner 与本次运行授权，服务 Realm 不受影响。',
       'ts_primitives.rs|event_subtree.rs|author_primitives.rs', '这是 Rust 的类型化路由选择，不是新增 TS 同名方法。显式 dispatch 仍使用其传入的 routing；范围必须属于同一 Runtime。')

review('PluginRunContext::effect_named|PluginRunContext::effect_async_named',
       '立即执行同步 setup 或推进异步 setup 的首次轮询；统一执行器收集返回清理闭包或 Effect 迭代/异步流产出的 disposer。逆序单次清理，迭代失败回滚已有产出；异步流关闭等待在途 next，收回最后产出后停止推进。setup 内另行登记的资源保持独立 Fiber 所有权。effect 返回组可 ready 或直接 await 初始化；effect_async 等待 setup 及流初始化，丢弃等待不取消执行。',
       'ts_primitives.rs|fiber_effect_scope.rs|async_primitives.rs|author_primitives.rs|control_primitives.rs',
       'Rust 用显式 Effect 结果类型表达 iterable/async iterable，不对任意 JS 对象做动态形态识别。后台 setup/stream 要求 Send + static；原本支持本地流的 ResourceGroupExt::collect_async 仍保留。')


review('sdk::Effect::empty|sdk::Effect::iter|sdk::Effect::try_iter|sdk::Effect::stream|sdk::Effect::try_stream|sdk::IntoEffect::into_effect',
       '构造统一 effect 的空结果、同步或异步清理序列；try 形式把产出失败交给统一回滚。构造不提前遍历输入，setup 执行时逐项收集，返回的单个清理闭包无需包装。清理序列逆序执行，某项失败或 panic 后仍继续收回其余资源。', 'control_primitives.rs', 'Rust 显式标注迭代形态；不识别任意 JS 对象。')
review('ResourceGroup::ready', '等待 effect 初始化和清理序列生产完成，失败保留其原因；不触发清理，丢弃等待不取消工作。ResourceGroup 的 IntoFuture 提供同样等待并返回原组。', 'control_primitives.rs', '')
review('AnyListenerRegistration::owner|ListenerRegistration::owner', '取得本次登记调用方的同一 PluginRunContext，供接管者登记替代资源；不改变 owner 或生成新代次。', 'control_primitives.rs', '')
review('AnyListenerRegistration::wrap|AnyListenerRegistration::wrap_async|ListenerRegistration::wrap|ListenerRegistration::wrap_async', '包装原回调而不要求通用检查知道事件类型。四种角色共用调用链身份及有效期管理，分别保留同步返回、异步结果、mapper 参数和中间件 next；嵌套包装在有效期内可重复调用，异步尾结束后保存的调用被拒绝。wrap 保持执行形态，wrap_async 将同步形态提升为异步；原始错误、once 和 scope 继续沿普通事件路径执行。', 'control_primitives.rs', '同步包装不能悄悄返回 Promise；需要异步包装时显式选择 wrap_async。')
review('AnyListenerRegistration::takeover|ListenerRegistration::takeover', '返回指定的替代 disposer，立即短路后续登记检查并跳过默认登记。允许调用原 owner 登记其他事件，原事件的递归接管仍报错。替代资源的 once/scope 和清理由接管者负责。', 'control_primitives.rs', '')
review('ListenerCall::context|ListenerCall::args|ListenerCall::run', '读取同一监听调用上下文及类型正确的参数，run 执行被包装的原回调；可在当前调用链中重复调用。包装完成后保存的调用失效，其他调用链不能借用该执行资格。异步包装的有效期持续到返回 Future 完成。', 'control_primitives.rs', '')
review('ListenerResult::empty|ListenerResult::value|ListenerResult::promise|ListenerResult::into_value|ListenerResult::resolve', '类型擦除的空值、普通结果或 Promise；普通包装可原样转交，确需修改时显式核对 Rust 类型。await 展开 Promise，resolve 取得指定类型；错误保留。不会要求普通事件作者使用此高级登记拦截结果。', 'control_primitives.rs', '')
review('ServiceRef::with_value', '替换本次读取可见值，继续保留原发布 occurrence、提供者、调用方及调用期间资源保护。旧提供者撤销后拒绝新调用；不能凭此取得发布修改权限。', 'control_primitives.rs', '')
review('ServiceRead::new|ServiceRead::downcast', '控制链中的类型擦除 ServiceRef；保持精确提供者保护，读取结果交付时重新绑定原请求调用方。错误类型的替代结果被拒绝，不能把任意裸 Arc 当作服务授权。', 'control_primitives.rs', '')
review('ServiceGet::context|ServiceGet::name|ServiceGet::is_service|ServiceGet::next|ServiceNext::call', '读取请求调用方和服务类型，next 共享剩余同步控制链，可多次到达 terminal。next 可保存并跨任务调用；每次终端读取仍核对原调用方代次，同服务递归入口拒绝。普通 on 注册 InternalGet，返回结果可短路或包装真实读取。', 'control_primitives.rs', '控制钩子同步执行；异步服务工作通过服务方法表达。')
review('ServiceSet::context|ServiceSet::name|ServiceSet::is_service|ServiceSet::value|ServiceSet::replace|ServiceSet::next', '读取和类型正确地改写候选写入，next 执行后续钩子及精确发布的真实提交；需在 next 前返回 false 才能否决本次调用，next 已提交的值不会因后来返回 false 回滚。保存的 next 在原权限有效时仍可稍后提交。回调在锁外执行，next 返回时可读取提交值。错误、失效凭据和递归不会授予其他 owner 写权限。', 'control_primitives.rs', '')

review('ListenerResult::into_future',
       '把同步返回值或已启动的监听 Promise 转为可等待 Future；等待不重复执行监听，错误原样返回。', 'control_primitives.rs|event_invocation.rs', '')
review('BailResult::into_future',
       '把 bail 的同步值或已启动 Promise 转为统一 Future；同步值先经微任务检查点再完成，异步拒绝在 await 结果中取得。', 'async_primitives.rs|event_invocation.rs', '')
review('ResourceGroup::into_future',
       '等待 effect setup/迭代收集完成后交付同一资源组，不在等待完成时关闭资源；收集失败返回 Arc<CallbackError>。', 'control_primitives.rs|ts_primitives.rs', '')

def review_inventory(root: pathlib.Path, inventory: dict) -> dict:
    check_reviewed_sources(root)
    data = deepcopy(inventory)
    methods = {'method', 'trait-fn', 'trait-method', 'fn'}
    unclassified = [row['id'] for row in data['apis'] if row['kind'] in methods and row['id'] not in rules]
    if unclassified:
        raise ValueError(f'Unreviewed methods: {unclassified}')
    known = {row['id'] for row in data['apis']}
    if set(rules)-known:
        raise ValueError(f'Stale review rules: {set(rules)-known}')

    for row in data['apis']:
        actual = hashlib.sha256((root/row['file']).read_text(encoding='utf-8').encode('utf-8')).hexdigest()
        if row.get('source_sha256') != actual:
            raise ValueError(f"AST source changed or lacks its extraction hash: {row['file']}; regenerate the inventory")
        if row['id'] in rules:
            row.update(rules[row['id']])
            for path in row['verification']:
                if not (root/path).is_file():
                    raise ValueError(f'Missing API regression source: {path}')
            row['review_status'] = '🟡 已读实现，仍有差异/待验证边界' if row['remaining_gap'] else '🧾 已读实现，有所列 Rust 测试'
        else:
            row['review_status'] = '🔷 类型/数据契约已核对'
            row['notes'] = '公开类型/字段/枚举/关联项；按 AST 签名核对。该记录不单独证明所属行为已适配；具体方法与错误路径见同类型条目。'
            row['remaining_gap'] = ''
            row['verification'] = []

    data['review_policy'] = '所有行为方法显式逐项规则；未知方法失败。类型/数据单列，测试引用不等于 TS 差分全覆盖。PluginRunContext 的 Deref 转发参见 Context，标准 Clone/Debug/From 派生不重复作为插件功能。'
    data['native_version'] = tomllib.loads((root/'crates/cordis/cordis-rs/Cargo.toml').read_text(encoding='utf-8'))['package']['version']
    data['source_state'] = 'working tree; per-record source_sha256 identifies reviewed UTF-8 implementation with LF newlines'
    data['source_hash_policy'] = 'lf-newlines-v1'
    data['method_count'] = sum(row['kind'] in methods for row in data['apis'])
    return data


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--root', type=pathlib.Path, default=DEFAULT_ROOT)
    parser.add_argument('--input', type=pathlib.Path)
    parser.add_argument('--output', type=pathlib.Path)
    args = parser.parse_args()
    root = args.root.resolve()
    source = args.input or root/'tmp/cordis-api-reference/ast.json'
    output = args.output or root/'tmp/cordis-api-reference/reviewed-api.json'
    output = intermediate_directory(root, output.parent) / output.name
    data = review_inventory(root, json.loads(source.read_text(encoding='utf-8')))
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(json.dumps(data, ensure_ascii=False, indent=2)+'\n', encoding='utf-8')
    print(json.dumps(dict(records=data['count'], methods=data['method_count'], unreviewed_methods=0)))
