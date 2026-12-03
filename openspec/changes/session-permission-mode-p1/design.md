# 会话权限模式模块详细设计

## Context

状态：业务行为已在本会话逐项对齐；本文是待审查的接口和实现方案，Rust 代码尚未修改。阅读顺序：D1-1 看代码位置，D1-2 看内存，D1-3 看参数，D1-4～D1-6 看流程。

当前实现已有 SessionPermissionMode、ManageSessionPermissionMode、SessionPermissionModeService，分别承担业务实现、公共契约、Cordis 服务包装。现在 create 单独建记录、set 要求记录存在、get 未命中返回 SessionNotFound；这些行为将按本文修改。动机见 [proposal.md](proposal.md)。

### 横切约定

策略: 自主设计
参考源: 本会话用户确认的行为为优先依据；旧设计仅用于结构与差异对照。

- 旧设计位于 `D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/权限与安全/详细设计/`：`00-总览-架构概览.md::14. 权限模块的内部状态`、`02-query-session-permission-mode.md::内部处理流程`、`03-switch-session-permission-mode.md::plan 模式记住前置模式`。
- 与旧稿不同：允许恢复 bypass；模式变化不写 setting；显式选择优先于 plan 恢复；不存在独立 create 接口。
- 用户曾选择切换时写配置，随后明确撤回。任何“默认保存、保存失败静默、仅 bypass 不保存”的旧讨论均已作废；最终规则是所有模式都不写配置。
- 本文只设计会话模式管理；规则存储、路径授权、六种模式的 evaluate 算法及审批状态机继续分别设计。
- 不自建插件代次、注册控制、服务许可或任务调度。Cordis 负责插件和服务生命周期。
- 沿用仓库测试布局：所有用例位于 crate 的 tests/；本次文档生成不运行实施任务。
- 不改原始 checkout 或设计仓中的历史设计。本分支详细设计是后续本模块实施依据，旧框架文档仍说明当前代码。

### 知识路由

tags: [async]
routed_skills: [rust-async]

已读取运行包中的 rb-knowledge-routing/routing.yaml、signal-keywords.yaml 和 rust-async 的 async-constraints.md；本模块沿用当前 Tokio/PermissionFuture，不迁移运行时。短数据锁不跨 await；异步操作必须保持 Send。

PB-A unavailable / PB-C unavailable：当前工具目录没有 project-brain 查询能力；依据本地源码和已确认需求设计，不声称已查图谱。

## Goals / Non-Goals

目标：实现“会话标识 → 当前模式与 plan 前置模式”的唯一内存事实源；让新增、查询补建、切换、恢复和删除具备确定的参数与返回值。

边界：调用方传身份、可选目标和可选配置目录，不传存储对象或已解析配置。业务实现内部持有存储，并消费配置插件发布的服务。配置插件负责配置文件、合并和缓存。

## Decisions

### 文件结构

路径缩写仅用于本表：C=`crates/core/contracts/core-contracts`；S=`crates/core/contracts/core-services`；P=`crates/core/plugins/agent-permissions-and-security/authorization-and-approval`。除新增测试文件外均为现有文件。

| 文件 | 职责 | 依据 | 归属任务 |
|---|---|---|---|
| C/src/permission/session_permission_mode.rs | 调整管理契约，增加 pre_plan_mode、会话路径字段和恢复方法 | 本文 D1-2、D1-3 | 1 |
| S/src/permission/session_permission_mode.rs | 对同一个后端转发四个普通方法及既有 CAS 方法 | 本文 D1-1、D1-3、D1-8 | 1 |
| P/src/permission_evaluate/session_permission_mode.rs | 内存事实源及所有模式管理分支 | 本文 D1-2、D1-4～D1-8 | 1 |
| P/src/permission_evaluate/evaluate_permission.rs | 适配 get 的目录参数，保留真实事件字段 TODO | 本文 D1-3、D1-9 | 1 |
| P/src/plugin/permission_evaluate.rs | 创建唯一共享实例，消费配置插件服务并发布现有服务 | 本文 D1-1、D1-7 | 1 |
| P/tests/session_permission_mode.rs（新增） | 经真实 Cordis Service 验证本文行为 | 本文 Test Design | 1 |
| P/tests/support/permission_evaluate.rs | 迁移 open 和测试用服务代理；挂载可控配置服务及模式能力 | 本文 D1-9、Test Design | 1 |
| P/tests/permission_mode.rs | 迁移旧签名，保留模式发现、可用性和版本回归 | 本文 D1-8、D1-9 | 1 |
| P/tests/permission_rules.rs | 补充构造 SessionSnapshot 时的新字段 | 本文 D1-2、D1-9 | 1 |
| P/tests/permission_approval_effects.rs | 迁移普通 set 签名，保留已有模式授权 CAS 行为 | 本文 D1-8、D1-9 | 1 |
| docs/permission-framework.md | 实施后更新“权限模式和会话状态”导读 | 本文 D1-9 | 1 |
| scripts/cordis_api_audit/api_reference_content.py | 实施后更新受影响公共业务 API 行为说明 | 本文 D1-9 | 1 |
| docs/rust-cordis-api/index.html | 实施后由原生成脚本更新；禁止手改 | 本文 D1-9 | 1 |

当前本次变更只创建本 change 的四类设计产物，并在已有框架导读中增加设计入口；上表是未来实施写集。SDK 和存储中存在的同名 SessionSnapshot 是其他类型，不因名字相同修改。

### D1-1. 代码入口和调用关系

```mermaid
flowchart TD
    Caller[会话初始化 / 模式操作 / 权限判断] --> Service[SessionPermissionModeService]
    Service --> Port[ManageSessionPermissionMode 契约]
    Port --> Impl[SessionPermissionMode 实现]
    Impl --> Memory[(本插件唯一会话权限内存)]
    Impl -->|仅初始化且没有显式目标| Settings[配置插件发布的 ConfigService<br/>get_merged_settings]
    Impl --> Modes[现有 GetPermissionMode 模式查询]
```

PermissionEvaluatePlugin.apply 创建一个 Arc<SessionPermissionMode>。服务包装与内部权限判断共享这个实例；外部请求不需要携带它。代码文件仍使用 session_permission_mode.rs，不另建 sessions/catalog/coordinator 文件。

会话创建时调用 set(scope, None) 初始化，或在已有明确选择时调用 set(scope, Some(mode))。权限判断调用 get(scope)。会话明确销毁时调用 remove(scope)。具体事件名称、真实 sessionId 字段和销毁通知由后续接入层确认，现有中文 TODO 保留。

### D1-2. 内存变量、键和返回数据

业务上是 sessionId 与模式的对应关系。源码沿用 EvaluationScope 的可信隔离，键为 subject + workspace + session；其中 session 就是 sessionId。不同主体或工作区的相同 session 字符串不能互相覆盖。scope 从可信接入上下文建立，业务不从工具 input 自行相信 subject。

在现有 SessionSnapshot 中新增：

```rust
pub pre_plan_mode: Option<ModeBinding>,
// 会话工作目录、原始工作目录，以及依赖会话信息的系统白名单路径。
pub session_paths: SessionPaths,
```

ModeBinding 已有 mode_id 和 state_schema。这里保存前置模式标识及格式，不保存旧插件实例，也不保存工具调用。恢复时重新查询当前可用模式，使用其 on_enter 构造状态，不恢复旧状态 JSON。

| SessionSnapshot 字段 | 含义 | 是否已有 |
|---|---|---|
| scope | 本会话的可信身份与 sessionId | 已有 |
| revision | 成功业务变更的版本 | 已有 |
| binding | 当前模式 ID 与状态格式 | 已有 |
| state | 当前模式自己的业务状态 | 已有 |
| pre_plan_mode | 进入 plan 前的模式；未记录时为 None | 新增 |
| session_paths | 会话工作目录、原始工作目录、依赖会话信息的系统白名单路径；供规则读取、路径安全和白名单检查使用 | 新增 |

SessionPermissionMode 保持 data: Mutex<SessionData>，其中 sessions: BTreeMap<EvaluationScope, SessionSnapshot> 是唯一会话模式表；receipts 保留既有 CAS 命令回执。增加 write: tokio::sync::Mutex<()>，串行化状态写操作，详见 D1-8。

初始化 revision=0，pre_plan_mode=None。当前模式、模式状态或前置记录发生变化时 checked_add(1)；重复选择同一有效模式、不传目标读取和重复 plan 不变更版本。版本溢出返回 StoreFailure，不提交新记录。返回值是状态副本，调用方不能直接修改内部 Map。

### D1-3. 接口参数和返回值

下列是计划中的 Rust 契约，放入 C/src/permission/session_permission_mode.rs；尚未修改源码。PermissionFuture、EvaluationScope、SessionSnapshot、PermissionError 沿用现有定义。

```rust
pub trait ManageSessionPermissionMode: Send + Sync {
    fn set_session_permission_mode(
        &self,
        scope: EvaluationScope,
        mode: Option<String>,
    ) -> PermissionFuture<'_, SessionSnapshot>;

    fn get_session_permission_mode(
        &self,
        scope: EvaluationScope,
    ) -> PermissionFuture<'_, SessionSnapshot>;

    fn restore_session_permission_mode(
        &self,
        scope: EvaluationScope,
    ) -> PermissionFuture<'_, SessionSnapshot>;

    fn remove_session_permission_mode(
        &self,
        scope: EvaluationScope,
    ) -> PermissionFuture<'_, ()>;

    // 既有高级授权接口保持签名，详见 D1-8。
    fn compare_and_set_session_permission_mode(
        &self,
        scope: EvaluationScope,
        expected_revision: u64,
        mode: String,
        command_key: String,
    ) -> PermissionFuture<'_, ModeSelectionReceipt>;
}
```

四个普通操作说明：

| 方法 | scope | mode | 返回 | 调用场景 |
|---|---|---|---|---|---|
| set | 必填，含 sessionId 和可信隔离信息 | Some(目标 ID) 或 None 当前完整 SessionSnapshot | 会话初始化、明确切换 |
| get | 同上 | 无此参数 当前完整 SessionSnapshot；未命中时补建 | 权限判断、显示当前模式 |
| restore | 同上 | 无此参数 恢复后的 SessionSnapshot | 专门的“退出 plan 并恢复”操作 |
| remove | 同上 | 无此参数 | 成功为 () | 会话明确销毁 |

create_session_permission_mode 从契约、包装和实现删除，不保留另一个有不同语义的创建入口。set 中的 None 表示没有传模式；Some(空字符串) 是错误输入，不当成 None。

scope.subject 和 scope.session 为空或仅空白时返回 InvalidRequest；workspace=None 沿用现有含义。模式名是 GetPermissionMode 使用的业务 ID，沿用扩展查询，不把六种模式写死为封闭枚举。

接口不接收工作目录参数。需要工作目录时，权限插件根据 scope 中的 sessionId 向会话模块查询，并缓存在该会话的权限记录里；工作目录不由调用方或工具模块传入。会话路径只是缓存：不提供设置方法；缓存不存在时重新查询，会话模块通知会话信息变化时清除缓存并重新查询。会话模块目前没有按 sessionId 查询工作目录的方法，提供之前使用插件配置的默认工作目录并保留中文 TODO。命中内存或明确选择模式时不读取配置。

### D1-4. set 和 get 的完整处理

| 内存是否存在 | mode 参数 | 行为 |
|---|---|---|
| 有 | Some(target) | 按 D1-5 切换；不读配置 |
| 有 | None | 返回当前状态；不读配置、不改模式 |
| 无 | Some(target) | 直接以 target 建记录；不读配置，pre_plan_mode=None |
| 无 | None | 读取 setting 默认模式；未配置或读取失败使用 default；建立记录 |

get(scope) 的业务结果等同 set(scope, None)。实现共用一个内部获取或初始化分支，避免 get/set 各写一份初始化。

```mermaid
flowchart TD
    A[set：scope 和可选 mode] --> V[检查输入]
    V --> B{内存有记录?}
    B -->|有| C{传了 mode?}
    C -->|无| RETURN[返回内存记录]
    C -->|有| SWITCH[执行显式模式切换]
    B -->|无| D{传了 mode?}
    D -->|有| DIRECT[直接使用传入模式]
    D -->|无| READ[读取 setting 默认模式]
    READ --> FALLBACK[未配置 / 读取失败则用 default]
    DIRECT --> INIT[创建模式状态并提交记录]
    FALLBACK --> INIT
    SWITCH --> OUT[返回已提交状态]
    INIT --> OUT
```

明确指定 target 时，通过现有 GetPermissionMode 查找能力、执行 on_enter/on_exit 的状态准备和 is_available 检查；失败则返回对应模式错误，原记录不变。首次直接指定 plan 不虚构之前模式；之后 restore 因前置记录为空转为 default。

配置值处理补全约定：空值或配置的模式不存在、格式非法、不可用时按旧 query 设计回退 default；default 本身若未注册或不可用，则返回模式错误，不伪造可执行的 default。显式目标错误不静默替换成 default。此段是结合旧设计补齐的错误边界，供本轮文档审查。

初始化成功后记录保留；setting 之后变化不会自动覆盖已有会话的内存模式。读取失败初始化为 default 后，也不会因为下一次读取恢复成功就自动覆盖。

### D1-5. 显式切换与 plan 前置记录

| 当前记录 | 显式目标 | 提交动作 |
|---|---|---|
| 不存在 | 任意有效目标，包括 plan | 直接建立目标记录，pre_plan_mode=None |
| 非 plan | plan | 将当前 binding 保存至 pre_plan_mode；构造并提交 plan 状态 |
| plan | plan | 返回当前记录；不覆盖 pre_plan_mode |
| plan | 任意非 plan 目标 | 使用明确目标，清除 pre_plan_mode，不执行隐式恢复 |
| 非 plan | 任意非 plan 目标 | 正常切换，pre_plan_mode=None |

前置记录与当前 binding/state/revision 在同一次内存提交中更新。准备目标失败时，它们全部保留旧值。普通 set、恢复和 CAS 使用同一状态转换规则，避免三条路径产生不同的 plan 记录。

模式切换不调用配置写入，不调用审批，不直接增删规则。on_enter/on_exit 沿用现有“计算状态且无不可逆副作用”的契约；具体 auto 等模式额外业务仍归对应模块设计。

### D1-6. restore 和 remove

restore 在当前模式为 plan 时：有 pre_plan_mode 就选它的 mode_id，无记录就选 default；重新查询目标能力并构造状态，成功后清除 pre_plan_mode。允许恢复 bypassPermissions，处理与其他有效目标一致。目标已不可用时返回模式错误，保留当前 plan 与前置记录，不能清掉恢复资料后再报错。

restore 在已有非 plan 记录时直接返回当前状态；记录不存在时共用初始化逻辑，若初始模式为 plan 则按“没有前置模式”恢复 default。这两项是接口幂等与缺失记录的实施约定，可在文档评审中调整。

remove 只清理当前 scope 的 sessions 记录和既有 CAS receipts；找不到记录也返回成功。它不先初始化、不读配置、不取消其他插件的审批、不删除工作目录共享规则。明确会话销毁时调用，工具结束、Turn 结束和暂时不活跃均不触发删除。

进程重启内存为空；后续有效会话调用重新按 D1-4 建立状态，不承诺跨重启恢复原选择。销毁之后禁止再接纳该旧会话请求的职责属于会话/事件接入层；本模块不会为了实现这个职责引入生命周期管理器。

### D1-7. 从配置插件获取 setting

依赖依据是 `D:/codeDevelopment/rust/CodeAgentDesign/function_spec/内核/Core-Infra/详细设计-内核-基础设施-03-配置管理.md::ConfigService——插件对外唯一入口` 与该文 SettingsProvider 公共契约：

```rust
// 由配置插件提供，权限插件消费；不是在权限模块中新建此接口。
fn get_merged_settings(&self, cwd: Option<&str>) -> Result<MergedSettings>;
```

调用关系固定为：权限插件 → Cordis 查询配置插件发布的 ConfigService → 用会话工作目录调用 get_merged_settings → 从合并配置取 permissions.defaultMode。配置来源优先级、读文件和配置缓存均属于配置插件。权限模块不新增 ReadDefaultPermissionMode 或可注入配置读取回调，不在 PermissionConfig 中再包装一个配置提供者。

读取只发生在 D1-4 的“无记录且没有明确目标”分支。服务不存在、调用失败或配置字段缺失时使用 default 并写入内存，遵守用户已确认的回退。显式目标和内存命中不请求配置。整个模块不调用配置写接口。

当前代码核对：配置 L2 位于 crates/core/plugins/infrastructure/configuration-and-feature-flags，已发布 ProfileService::current；它的现有 Profile 没有 permissions.defaultMode 字段，仓内尚无上述 get_merged_settings 实现。因此这里是已有配置插件详细设计规定的目标依赖，不能把 ProfileService::current 冒充该接口。实施配置读取任务须先与配置插件确认并交付其公共 ConfigService/SettingsProvider 契约；权限侧随后消费其 core-services 契约，不在自己的 crate 仿造配置插件。

插件依赖按配置插件实际交付的服务类型由 Cordis 声明和获取；业务只保留调用引用。当前文档不杜撰已可编译的 Service 类型路径。服务缺失的 default 回退需要保留，但它不代表 setting 读取已接通。P/tests/support 挂载同契约可控配置服务来验证消费行为；生产配置交付后补真实配置插件组合验证。

### D1-8. 并发、版本与高级授权兼容

已有记录的纯查询在短 data 锁中克隆状态即可返回。新增、切换、恢复、删除和 CAS 通过同一个 write 异步锁排序；拿到 write 后重新读取 sessions，再决定是否需要读配置和准备目标。data 的标准库锁不跨 await。该第一版使用全模块写锁，配置读取慢会延迟其他写入；后续有实际指标再按会话优化，不先增加锁注册表。

这个顺序保证：两个首次查询只建立一条记录；缺失查询与显式选择竞争时按实际提交顺序执行，晚读取不能在未重新检查内存的情况下覆盖已选模式；remove 与已持有 write 的切换按顺序提交。查询允许观察更新前或更新后的完整状态，不得观察半个 binding/pre_plan_mode。

所有 on_enter/on_exit/is_available await 均在 data 锁外；失败不修改 sessions、revision 和 receipts。回调不得重入本服务的写方法，否则会等待自身的 write 锁；回调按现有契约只准备模式状态。锁中毒、分配或版本溢出转 StoreFailure，不 panic、不默认批准工具。

既有 compare_and_set_session_permission_mode 继续用于 SessionModeGrantEffect：先校验非空 command_key，再查同键回执；同参数重试返回原回执，异参数返回 IdempotencyConflict。新命令要求记录存在且 revision 匹配，否则 SessionNotFound/StateConflict，不自行创建审批授权对象。成功后按 D1-5 更新并原子保存回执；同 effect_id 重试不得重新进入模式或恢复已删除会话。这个高级接口不替代普通 set 的自动新增语义。

### D1-9. 实施迁移与文档维护

1. 在公共契约和 Service 包装同时修改 set 的 mode/返回类型，增加恢复/读取端口/前置字段，删除 create。permission/mod.rs 已用通配重新导出，无需另造入口。
2. 重构同一个 SessionPermissionMode 实现，内部消费配置插件服务；不增加第二套会话 Map。保留已有模式查询和无副作用状态钩子。
3. Plugin.apply 组合配置服务依赖。现有真实事件接入 TODO 保留；内部 EvaluatePermission 调用 get 的方式不变，本 change 不改判断顺序。
4. 测试辅助 open 改调 set(Some(mode))；调用 set 后忽略结果的旧用法适配为显式丢弃成功快照；SessionSnapshot 字面量补 pre_plan_mode=None。迁移表中的旧测试不以删除回归代替签名迁移。
5. SessionModeGrantEffect 保持现有 CAS 签名和业务语义；本模块不修改审批状态机。用现有效果回归证明兼容。
6. 实施时更新 docs/permission-framework.md 受影响导读，以及原 API 审查内容并运行 `python -B scripts/cordis_api_audit/build_api_reference.py` 和同命令的 `--check`。本次仅新增设计文档，尚无 Rust 接口变化，不提前生成未来 API HTML。

## Risks / Trade-offs

- [配置生产读取契约尚未在本代码库提供] → 依赖配置插件详细设计中的 get_merged_settings；先确认提供方交付，再消费其服务，不在权限模块造替代接口。
- [全模块写锁增加等待] → 内存命中 get 不取写锁；第一版保持实现简单，后续依据数据优化。
- [默认模式能力不存在] → 返回 ModeUnavailable 等模式错误，既不假装已初始化，也不将错误当作工具执行许可。
- [业务决策已对齐，补全边界仍需审阅] → D1-4 的非法配置、D1-6 的非 plan 恢复及 D1-8 的并发为明确列出的实施约定，不冒充用户逐项确认。

## Migration Plan

本次只交付设计；所有 tasks 保持未勾选。后续与其他模块对齐后安排实施。签名破坏性变更须与受影响本地调用者同批更新，检查没有旧 create 调用遗留；回退实现时一并回退契约与调用者，不让新旧 Service 签名混用。既有 permission-framework-p1 未关闭的真实事件接入事项继续保留。

## Open Questions

配置插件目标调用已确定为 get_merged_settings；其 Rust 公共 Service 交付路径及 MergedSettings 字段类型需跟配置插件提供方冻结，是读取任务的前置依赖，不改变本模块业务行为。工作目录由会话模块按 sessionId 提供，其查询方法待会话模块提供后接入。

## Test Design

### 测试策略

新增 P/tests/session_permission_mode.rs，经真实 SessionPermissionModeService 构造和查询状态。使用配置插件公共契约的可控 Service 统计读取次数、返回缺失/错误；模式使用既有 FixedMode 测试能力，不声称已实现六种权限判断算法。并发测试用屏障控制时序，不用长 sleep。所有行都是 sdv 公开业务验证，表中集合用参数化测试逐值覆盖。配置服务契约未交付时，配置读取相关实施与组合验证不能标为完成。

### Spec → Test 映射

| 行为 / Scenario | 前置 | Test Function | Type | 期望值与依据 |
|---|---|---|---|---|
| Explicit initial selection | 无记录，传 plan，配置 default | sdv_mode_explicit_initial | sdv | plan、pre=None、读配置0次 [design.md:157-190] |
| Configured initialization | 无记录，未传模式，配置 acceptEdits | sdv_mode_config_initial | sdv | acceptEdits、revision=0、读配置1次 [design.md:157-190] |
| Missing or failed settings | 无记录，配置分别 None/Err | sdv_mode_config_fallback | sdv | default、写入内存，第二次读取配置0次 [design.md:157-190] |
| Existing state lookup | 已存 plan，配置 default，分别 get/set(None) | sdv_mode_existing_lookup | sdv | 保持 plan 与 revision，不读配置 [design.md:157-190] |
| Explicit update | 已存 default，明确 acceptEdits | sdv_mode_explicit_update | sdv | acceptEdits，版本增加1，不读配置 [design.md:191-204] |
| Explicit mode rejection | Some(空白)/未知ID/能力不可用/钩子失败 | sdv_mode_explicit_rejection | sdv | 返回对应错误，旧 binding/pre/revision 不变 [design.md:101-156] [design.md:157-190] |
| Invalid configured mode | 配置空白/未知/不可用，default能力可用 | sdv_mode_invalid_config | sdv | 回退 default；default也不可用时返回模式错误 [design.md:157-190] |
| Remember and repeat plan | default→plan→plan | sdv_mode_plan_remember | sdv | pre=default；重复进入不覆盖且不增加版本 [design.md:191-204] |
| Restore previous mode | 任一内置非plan模式→plan→restore | sdv_mode_plan_restore | sdv | 恢复进入前模式、pre=None [design.md:205-214] |
| Explicit exit target | default→plan→明确acceptEdits | sdv_mode_plan_explicit_exit | sdv | acceptEdits，pre=None [design.md:191-204] |
| Missing previous mode | 首次配置或显式以plan初始化→restore | sdv_mode_plan_restore_missing | sdv | default、pre=None [design.md:205-214] |
| Idempotent restore | 当前非plan或记录不存在 | sdv_mode_restore_idempotent | sdv | 非plan不变；缺失按D1-6初始化并处理 [design.md:205-214] |
| No settings mutation | 六模式任意两模式切换及restore/remove | sdv_mode_memory_only | sdv | 提供方可观察配置内容始终不变；仅初次无目标允许读取 [design.md:215-231] |
| Session destruction | 两scope已有状态，remove其中一个两次 | sdv_mode_remove_scope | sdv | 其他scope不变；被删scope下一次查询重新读取配置 [design.md:205-214] |
| New process memory | 旧实例有选择，新建空实例 | sdv_mode_memory_reset | sdv | 新实例按配置初始化，不恢复旧选择 [design.md:205-214] |
| Scope separation | 同session字符串，不同subject/workspace | sdv_mode_scope_isolation | sdv | 分别保存和查询，不互相覆盖 [design.md:77-100] |
| Invalid scope | subject/session分别空白 | sdv_mode_invalid_scope | sdv | InvalidRequest，不读配置、不写记录 [design.md:101-156] |
| Concurrent initialization | 两个get以屏障竞争 | sdv_mode_concurrent_initial | sdv | 一份revision=0记录，配置只读1次 [design.md:232-241] |
| Initialization versus explicit choice | get缺失与set(Some(plan))竞争，两种顺序 | sdv_mode_concurrent_choice | sdv | 串行提交后的plan不被后续get覆盖 [design.md:232-241] |
| Versioned grant replay | 已存revision=0，CAS同键同/异内容重试 | sdv_mode_grant_replay | sdv | 重放原回执/冲突错误，不重复切换 [design.md:232-241] |
| Deleted grant target | 删除记录后新CAS及既有SessionModeGrantEffect回归 | sdv_mode_grant_missing | sdv | SessionNotFound；审批桥接无额外授权 [design.md:232-241] |
| Extensible modes | 注册集合外自定义ID并显式设置 | sdv_mode_custom_id | sdv | 自定义ID正常使用，未注册ID仍拒绝 [design.md:101-156] |
| Working directory lookup | 无记录无目标，会话模块返回不同的工作目录或不可用 | sdv_mode_working_directory | sdv | 返回的目录传给配置服务；不可用时使用默认目录并返回配置或默认模式 [design.md:215-231] |

测试集合：default、plan、acceptEdits、bypassPermissions、dontAsk、auto；普通 set 的模式对组合覆盖六值×六值；前置状态同时覆盖不存在、非plan、plan且有pre、plan且无pre；参数同时覆盖 None、合法Some、空白Some、未知Some。模式名称的集合外正面用自定义扩展，负面用未注册ID，不能把可扩展ID误当闭合枚举。

## Review Focus

1. 首次明确传 plan 且配置 default：最终 plan、pre=None、配置读取0次；由 sdv_mode_explicit_initial 覆盖。
2. 内存已有 bypass，配置 default，get 或 set(None)：保持 bypass；由 sdv_mode_existing_lookup 覆盖，并逐模式参数化。
3. default→plan→明确acceptEdits：不能恢复成 default；由 sdv_mode_plan_explicit_exit 覆盖。
4. 初始化读取延迟期间另有显式切换：不允许迟到初始化覆盖明确选择；由 sdv_mode_concurrent_choice 覆盖。
5. mode grant 对已删除会话的新命令不能自动创建会话：由 sdv_mode_grant_missing 覆盖。普通 set 的新增语义不应扩散到 CAS 授权。
