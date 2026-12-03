## Context

状态：权限与独立审批内部框架已实现；上游权限事件契约尚未提供，事件接入待完成。按最新确认，撤回工具侧接入与联合测试，只保留权限、Ask 及公共契约、业务桥接和相应测试。

已确认：权限模式必需、规则可剥离；权限返回 Allow/Deny/Ask，工具收到 Ask 后调用独立审批；新审批纯内存，Reply 支持 Once/Always/Reject，Always 由业务扩展处理。无工具自检、无沙箱授权点。

本轮进一步收紧职责：插件加载、替换、卸载、扩展资源撤销、服务引用有效性、在途调用与资源清理由 Cordis 基座负责。权限和审批只声明其提供的业务能力，并使用基座接口，不实现另一套运行时控制。

审批状态与效果业务逻辑的唯一入口为 [approval-design.md](approval-design.md)。现有持久审批/Turn恢复链、旧Gateway和六种具体模式不因本框架变更被删除或隐含迁移。

### 横切约定

策略: 自主设计
参考源: 外部权限分层设计及本会话确认的业务与基座职责边界。

- 公共业务 Trait/DTO 在 core-contracts，服务接入在 core-services，实现归现有 authorization-and-approval L2 的唯一 crate。
- 两个独立 Cordis 插件为 PermissionEvaluatePlugin 和 PermissionApprovalPlugin，各自声明服务；不新增 L2/crate 或改冻结插件清单。
- 业务不实现服务代次控制、调用许可、插件装卸、卸载排空或通用任务所有权管理。
- 模式定义、会话模式选择、规则数据版本、审批状态和幂等回执属于业务，仍需实现。
- 使用 Cordis 提供的扩展注册、服务引用、事件、定时及受管异步操作；具体基座 API 以仓库现有文档为准，不在本文件另定义一套。
- 源码生命周期适配集中在 src/plugin.rs / src/plugin/；测试在 tests/，主集成入口为 tests/plugin.rs。
- 本轮仅修改权限与 Ask 范围及公共契约；不修改 Cordis 源码、外部设计仓或其他进行中的工作，工具侧实现不在交付范围。

### 知识路由

tags: [async]
routed_skills: [rust-async]

业务异步端口采用对象安全的 Send Future。基座接口阅读入口为 docs/rust-cordis-api/index.html。若对接所需能力不满足，应单列 Cordis 任务；PB-A/PB-C 当前不可用，不据此臆造基座已有能力。

## Goals / Non-Goals

Goals：两个插件一次开发与业务联合验收；动态模式、通用评估扩展、规则数据变更和 Always 扩展均能接入，权限核心不依赖规则实现或审批。

Non-Goals：开发基座插件管理器、注册控制协议、调用许可机制或任务管理器；六种具体模式算法、完整命令/路径规则语法、公开HTTP/SSE及旧产品链路迁移。

## Decisions

### 文件结构

C=`crates/core/contracts/core-contracts`；S=`crates/core/contracts/core-services`；P=`crates/core/plugins/agent-permissions-and-security/authorization-and-approval`。表内别名按该绝对仓库根展开，归属任务组均为 1。本表是本次生产/测试/导读写集；本 change 的设计产物自身另行保留。

| 文件 | 职责 | 依据 | 归属任务 |
|---|---|---|---|
| `Cargo.lock` | 新服务/测试依赖的锁定关系 | `specs/permission-framework/spec.md::Consistent policy composition`；`design.md::D1-12` | 1 |
| `C/src/lib.rs` | 导出权限、规则、Ask 公共模块 | `specs/permission-framework/spec.md::Consistent policy composition`；`design.md::D1-3` | 1 |
| `C/src/permission/mod.rs` | 权限领域入口 | `specs/permission-framework/spec.md::Consistent policy composition`；`design.md::D1-3` | 1 |
| `C/src/permission/model.rs` | 冻结调用、vote、三态与评估上下文 | `specs/permission-framework/spec.md::Consistent policy composition`；`design.md::D1-3` | 1 |
| `C/src/permission/permission_mode.rs` | 模式接口与元数据 | `specs/permission-framework/spec.md::Consistent policy composition`；`design.md::D1-3` | 1 |
| `C/src/permission/policy.rs` | 通用贡献与策略快照接口 | `specs/permission-framework/spec.md::Consistent policy composition`；`design.md::D1-3` | 1 |
| `C/src/permission/session_permission_mode.rs` | 会话选择和版本化变更接口 | `specs/permission-framework/spec.md::Consistent policy composition`；`design.md::D1-5` | 1 |
| `C/src/permission_rules/mod.rs` | 规则独立领域入口 | `specs/permission-rule-extension/spec.md::Generic rule contribution`；`design.md::D1-6` | 1 |
| `C/src/permission_rules/model.rs` | RuleSpec、版本、事务与回执 | `specs/permission-rule-extension/spec.md::Generic rule contribution`；`design.md::D1-6` | 1 |
| `C/src/permission_rules/ports.rs` | 规则管理、Store 与 Matcher 接口 | `specs/permission-rule-extension/spec.md::Generic rule contribution`；`design.md::D1-7` | 1 |
| `C/src/permission_approval/mod.rs` | 通用审批领域入口 | `specs/approval-service/spec.md::Independent approval plugin`；`approval-design.md::A2` | 1 |
| `C/src/permission_approval/model.rs` | 请求、scope、状态与回执 | `specs/approval-service/spec.md::Independent approval plugin`；`approval-design.md::A3` | 1 |
| `C/src/permission_approval/ports.rs` | 审批管理、Store、观察接口 | `specs/approval-service/spec.md::Independent approval plugin`；`approval-design.md::A2` | 1 |
| `C/src/permission_approval/effects.rs` | Always 计划与效果 handler 契约 | `specs/approval-service/spec.md::Independent approval plugin`；`approval-design.md::A9` | 1 |
| `S/src/lib.rs` | 导出权限、规则与 Ask Service | `specs/permission-framework/spec.md::Consistent policy composition`；`design.md::D1-12` | 1 |
| `S/src/permission/mod.rs` | 权限 Service 入口 | `specs/permission-framework/spec.md::Consistent policy composition`；`design.md::D1-12` | 1 |
| `S/src/permission/events.rs` | 候选事件草案；TODO：待上游确认后替换/移除 | `specs/permission-framework/spec.md::Consistent policy composition`；`design.md::D1-4` | 1 |
| `S/src/permission/extensions.rs` | 模式/策略服务声明与 Cordis 接入 | `specs/permission-framework/spec.md::Consistent policy composition`；`design.md::D1-9` | 1 |
| `S/src/permission/get_permission_mode.rs` | 查询可用权限模式与指定模式 | `specs/permission-framework/spec.md::Dynamic mode availability`；`design.md::D1-3` | 1 |
| `S/src/permission/get_permission_check_rules.rs` | 查询可用权限检查规则 | `specs/permission-framework/spec.md::Consistent policy composition`；`design.md::D1-3` | 1 |
| `S/src/permission/get_permission_rule_matcher.rs` | 查询规则匹配算法 | `specs/permission-rule-extension/spec.md::Matcher extension`；`design.md::D1-6` | 1 |
| `S/src/permission/check_permission_extension_id.rs` | 检查扩展业务 ID 是否有效且唯一 | `specs/permission-framework/spec.md::Dynamic mode availability`；`design.md::D1-3` | 1 |
| `S/src/permission/session_permission_mode.rs` | 会话模式管理服务 | `specs/permission-framework/spec.md::Consistent policy composition`；`design.md::D1-5` | 1 |
| `S/src/permission_rules.rs` | 独立规则管理服务 | `specs/permission-rule-extension/spec.md::Generic rule contribution`；`design.md::D1-6` | 1 |
| `S/src/permission_approval/mod.rs` | 审批服务入口 | `specs/approval-service/spec.md::Independent approval plugin`；`approval-design.md::A2` | 1 |
| `S/src/permission_approval/service.rs` | PermissionApprovalService 薄适配 | `specs/approval-service/spec.md::Independent approval plugin`；`approval-design.md::A2` | 1 |
| `S/src/permission_approval/get_permission_approval_handler.rs` | 效果业务契约的 Cordis 服务声明 | `specs/approval-service/spec.md::Independent approval plugin`；`approval-design.md::A9` | 1 |
| `S/src/permission_approval/events.rs` | 审批/效果结果类型化事件 | `specs/approval-service/spec.md::Independent approval plugin`；`approval-design.md::A11` | 1 |
| `P/Cargo.toml` | 已有 Tokio features 与 serde_json/getrandom 依赖 | `specs/permission-framework/spec.md::Consistent policy composition`；`design.md::D1-12` | 1 |
| `P/src/lib.rs` | 重新导出两插件和扩展构造入口 | `specs/permission-framework/spec.md::Consistent policy composition`；`design.md::D1-12` | 1 |
| `P/src/plugin.rs` | 汇总新插件入口，保留旧兼容入口 | `specs/permission-framework/spec.md::Consistent policy composition`；`design.md::D1-12` | 1 |
| `P/src/plugin/permission_evaluate.rs` | 会话服务装配；TODO：权限事件监听接入 | `specs/permission-framework/spec.md::Consistent policy composition`；`design.md::D1-12` | 1 |
| `P/src/plugin/permission_approval.rs` | 审批业务装配与关闭回调声明 | `specs/approval-service/spec.md::Independent approval plugin`；`approval-design.md::A6` | 1 |
| `P/src/permission_evaluate/mod.rs` | 权限框架入口 | `specs/permission-framework/spec.md::Consistent policy composition`；`design.md::D1-2` | 1 |
| `P/src/permission_evaluate/config.rs` | 模式/可选贡献装配配置 | `specs/permission-framework/spec.md::Consistent policy composition`；`design.md::D1-12` | 1 |
| `P/src/permission_evaluate/get_permission_check_rules.rs` | 获取本次权限判断要使用的可选检查规则数据 | `specs/permission-framework/spec.md::Dynamic mode availability`；`design.md::D1-5` | 1 |
| `P/src/permission_evaluate/evaluate_permission.rs` | evaluate_permission：执行权限检查 | `specs/permission-framework/spec.md::Consistent policy composition`；`design.md::D1-4` | 1 |
| `P/src/permission_evaluate/merge_permission_results.rs` | merge_permission_results：合并判断结果 | `specs/permission-framework/spec.md::Consistent policy composition`；`design.md::D1-4` | 1 |
| `P/src/permission_evaluate/session_permission_mode.rs` | 会话权限模式管理、版本与命令回执 | `specs/permission-framework/spec.md::Consistent policy composition`；`design.md::D1-5` | 1 |
| `P/src/permission_rules/mod.rs` | 可选规则入口 | `specs/permission-rule-extension/spec.md::Generic rule contribution`；`design.md::D1-6` | 1 |
| `P/src/permission_rules/evaluate_permission_rules.rs` | PermissionPolicy 规则实现 | `specs/permission-rule-extension/spec.md::Generic rule contribution`；`design.md::D1-6` | 1 |
| `P/src/permission_rules/manage_permission_rules.rs` | 规则事务、快照与授权回执 | `specs/permission-rule-extension/spec.md::Generic rule contribution`；`design.md::D1-7` | 1 |
| `P/src/permission_rules/match_permission_rules.rs` | 匹配器业务查询和编译格式校验 | `specs/permission-rule-extension/spec.md::Generic rule contribution`；`design.md::D1-7` | 1 |
| `P/src/permission_approval/mod.rs` | 通用审批实现入口 | `specs/approval-service/spec.md::Independent approval plugin`；`approval-design.md::A1` | 1 |
| `P/src/permission_approval/config.rs` | 配置、Clock/ID/StoreFactory | `specs/approval-service/spec.md::Independent approval plugin`；`approval-design.md::A5` | 1 |
| `P/src/permission_approval/process_permission_approval.rs` | 审批接口编排与命令处理 | `specs/approval-service/spec.md::Independent approval plugin`；`approval-design.md::A2` | 1 |
| `P/src/permission_approval/create_permission_ask.rs` | 创建询问用户的权限请求 | `specs/approval-service/spec.md::Independent approval plugin`；`approval-design.md::A2` | 1 |
| `P/src/permission_approval/state.rs` | 纯状态转移和回复矩阵 | `specs/approval-service/spec.md::Independent approval plugin`；`approval-design.md::A8` | 1 |
| `P/src/permission_approval/store.rs` | Store 适配与迁移回执 | `specs/approval-service/spec.md::Independent approval plugin`；`approval-design.md::A4` | 1 |
| `P/src/permission_approval/store/memory.rs` | 内存索引、观察与原子决定+job | `specs/approval-service/spec.md::Independent approval plugin`；`approval-design.md::A4` | 1 |
| `P/src/permission_approval/deadline.rs` | 请求到期业务处理与终态回收 | `specs/approval-service/spec.md::Independent approval plugin`；`approval-design.md::A5` | 1 |
| `P/src/permission_approval/effects.rs` | Always 效果业务处理与结果归档 | `specs/approval-service/spec.md::Independent approval plugin`；`approval-design.md::A10` | 1 |
| `P/src/permission_approval/check_permission_approval_plan.rs` | 检查授权计划与处理器的格式兼容 | `specs/approval-service/spec.md::Independent approval plugin`；`approval-design.md::A9` | 1 |
| `P/src/permission_approval_effects/mod.rs` | 业务授权适配入口 | `specs/approval-service/spec.md::Idempotent business grant adapters`；`approval-design.md::A9` | 1 |
| `P/src/permission_approval_effects/rule_grant.rs` | Always 规则授权适配 | `specs/approval-service/spec.md::Idempotent business grant adapters`；`approval-design.md::A9` | 1 |
| `P/src/permission_approval_effects/mode_grant.rs` | Always 模式变更适配 | `specs/approval-service/spec.md::Idempotent business grant adapters`；`approval-design.md::A9` | 1 |
| `P/tests/plugin.rs` | 保留旧入口并增加两插件测试模块 | `specs/permission-framework/spec.md::Consistent policy composition`；`design.md::D1-12` | 1 |
| `P/tests/plugin/permission_evaluate.rs` | 会话服务独立挂载、内部评估及候选事件未注册测试 | `specs/permission-framework/spec.md::Consistent policy composition`；`design.md::D1-12` | 1 |
| `P/tests/plugin/permission_approval.rs` | 审批关闭时的业务状态测试 | `specs/approval-service/spec.md::Independent approval plugin`；`approval-design.md::A12` | 1 |
| `P/tests/permission_evaluate.rs` | vote 矩阵与通用组合 | `specs/permission-framework/spec.md::Consistent policy composition`；`design.md::D1-4` | 1 |
| `P/tests/permission_mode.rs` | 可用模式查询、会话选择与状态兼容 | `specs/permission-framework/spec.md::Dynamic mode availability`；`design.md::D1-5` | 1 |
| `P/tests/permission_rules.rs` | 规则事务和 matcher 扩展 | `specs/permission-rule-extension/spec.md::Generic rule contribution`；`design.md::D1-7` | 1 |
| `P/tests/permission_approval_requests.rs` | 审批状态、等待、幂等与限额 | `specs/approval-service/spec.md::Reply state machine`；`approval-design.md::A12` | 1 |
| `P/tests/permission_approval_effects.rs` | Always、断线、不确定与业务适配 | `specs/approval-service/spec.md::Idempotent business grant adapters`；`approval-design.md::A12` | 1 |
| `P/tests/support/mod.rs` | 本批测试支持模块入口 | `specs/permission-framework/spec.md::Consistent policy composition`；`design.md::Test Design` | 1 |
| `P/tests/support/permission_evaluate.rs` | 模式/策略提供方、真实会话端口与内部编排器测试装配 | `specs/permission-framework/spec.md::Consistent policy composition`；`design.md::Test Design` | 1 |
| `P/tests/support/permission_approval.rs` | 可控时间、ID、效果与 Store 故障 | `specs/approval-service/spec.md::Independent approval plugin`；`approval-design.md::A12` | 1 |
| `docs/permission-framework.md` | 权限代码阅读指引、入口与逐文件职责 | `specs/permission-framework/spec.md::Consistent policy composition`；`design.md::D1-12` | 1 |
| `docs/approval-plugin.md` | 独立审批与 Always 扩展导读 | `specs/approval-service/spec.md::Independent approval plugin`；`approval-design.md::A9` | 1 |
| `docs/README.md` | 链接两插件导读 | `specs/permission-framework/spec.md::Consistent policy composition`；`design.md::D1-12` | 1 |

### D1-1. 设计模式及其业务落点

| 模式/机制 | 业务类型 | 用途 |
|---|---|---|
| 策略模式 | PermissionMode、PermissionPolicy、RuleMatcher | 各种业务判断独立实现 |
| 注册表/目录视图 | GetPermissionMode、GetPermissionCheckRules、GetPermissionRuleMatcher | 按业务 ID 查询当前可用能力；资源登记与撤销使用 Cordis |
| 组合与归约 | EvaluatePermission、merge_permission_results | 一个当前模式与零到多个通用扩展组合 |
| 依赖倒置 | EvaluatePermissionRules 实现 PermissionPolicy | 权限核心不引用规则 DTO、存储或匹配算法 |
| 桥接 | EvaluatePermissionRules → ManagePermissionRules / RuleMatcher | 存储与匹配算法分别变化 |
| 业务数据快照 | SessionSnapshot、CompiledRuleSet | 本次判断使用完整会话/规则数据版本 |
| 状态机与幂等 | ApprovalStateMachine、业务命令回执 | 审批决定与长期授权效果有明确事实 |

注册表保留业务索引和可用能力视图，不管理插件实例身份、资源所有者或服务生存期。

### D1-2. 内部结构与依赖

```mermaid
flowchart TB
    Cordis[Cordis 基座<br/>加载装卸 / 扩展与服务 / 受管任务]
    Cordis -. 提供可用扩展与调用能力 .-> Permission[PermissionEvaluatePlugin]
    Cordis -. 管理服务与任务 .-> Approval[PermissionApprovalPlugin]
    Tool[工具执行编排] -.->|TODO：真实事件与字段映射| Permission
    Permission -.->|TODO：事件接入时装配| Engine[EvaluatePermission]
    Engine --> Mode[当前 PermissionMode]
    Engine --> Policy[零到多个 PermissionPolicy]
    Rules[可选 EvaluatePermissionRules] -. 实现 .-> Policy
    Rules --> Repository[ManagePermissionRules / Matcher]
    Permission -->|Allow / Deny / Ask| Tool
    Tool -->|仅 Ask| Approval
    Approval -->|审批结果| Tool
```

权限核心只消费模式与通用策略契约。规则模块、审批模块都不反向注入权限核心。规则是可选业务贡献，不新增第三个产品逻辑插件。

### D1-3. 业务接口

以下为 Rust 风格业务契约草图；异步方法最终以对象安全的 BoxFuture 形式表达。

```rust
enum DecisionVote { Allow, Deny, Ask, Abstain }
enum PermissionDecision {
    Allow { reasons: Vec<DecisionReason> },
    Deny { reasons: Vec<DecisionReason> },
    Ask { details: AskDetails },
}
struct AskDetails {
    title: String,
    message: String,
    details: JsonValue,
    reasons: Vec<DecisionReason>,
}
struct Evaluation {
    request: FrozenToolCall,
    session: SessionSnapshot,
}
trait PermissionMode: Send + Sync {
    fn descriptor(&self) -> ModeDescriptor;
    async fn is_available(&self, session: &SessionSnapshot) -> Result<bool>;
    async fn evaluate(&self, eval: &Evaluation) -> Result<VoteWithReason>;
    async fn on_enter(&self, transition: &ModeTransition,
        state: SessionState) -> Result<SessionState>;
    async fn on_exit(&self, transition: &ModeTransition,
        state: SessionState) -> Result<SessionState>;
}
trait PermissionPolicy: Send + Sync {
    fn descriptor(&self) -> PolicyDescriptor;
    async fn snapshot(&self, scope: &EvaluationScope)
        -> Result<Arc<dyn PolicySnapshot>>;
}
trait PolicySnapshot: Send + Sync {
    async fn evaluate(&self, eval: &Evaluation) -> Result<VoteWithReason>;
}
trait ManageSessionPermissionMode {
    async fn create_session_permission_mode(&self, session: SessionInit, mode: ModeId) -> Result<()>;
    async fn set_session_permission_mode(&self, session: SessionId, mode: ModeId) -> Result<()>;
    async fn get_session_permission_mode(&self, session: SessionId) -> Result<ModeBinding>;
    async fn compare_and_set_session_permission_mode(&self, session: SessionId,
        expected_revision: SessionRevision, mode: ModeId,
        command_key: IdempotencyKey) -> Result<ModeSelectionReceipt>;
    async fn remove_session_permission_mode(&self, session: SessionId) -> Result<()>;
}
```

ModeDescriptor 使用字符串 mode_id 和业务 state_schema；它们表示模式名称与会话状态格式，不表示插件加载实例。ModeBinding 保存选中的业务模式及其状态格式，不保存插件实例身份。评估发现当前模式不支持该状态格式时返回 ModeStateIncompatible；只有显式会话选择可初始化新状态。

GetPermissionMode 对业务提供 get_permission_modes(session?) 和 get_permission_mode(mode_id)；GetPermissionCheckRules 提供当前配置中适用策略的查询。这些视图使用 Cordis 当前可用扩展，不暴露自定义插件注册控制 API。模式/规则按需解析 input，不设强制工具适配器关卡。AskDetails 没有审批 ID 或长期授权执行计划，后者由工具业务适配生成。

### D1-4. 不认识规则的编排器

```text
读取会话业务快照和基座当前扩展视图
  → 根据会话 mode_id 查询模式，检查可用性和状态格式
  → 获取通用策略的业务数据快照
  → 模式 evaluate
  → 遍历策略 evaluate
  → 固定归约
  → 返回 Allow / Deny / Ask
```

核心没有 RuleProvider 字段或规则专用分支。无规则时通用策略集合自然不含 EvaluatePermissionRules。已配置扩展调用失败不能假装它没有意见；返回明确错误，工具不执行。

| a / b | Allow | Deny | Ask | Abstain |
|---|---|---|---|---|
| Allow | Allow | Deny | Ask | Allow |
| Deny | Deny | Deny | Deny | Deny |
| Ask | Ask | Deny | Ask | Ask |
| Abstain | Allow | Deny | Ask | Abstain |

归约完成后 Abstain 归一为 Ask。权限不创建审批，也不等待 Reply。

### D1-5. 动态增加模式与会话选择

```mermaid
sequenceDiagram
    participant Provider as 模式提供方
    participant Cordis as Cordis
    participant Catalog as GetPermissionMode 业务视图
    participant Session as 会话管理
    Provider->>Cordis: 按基座规范声明 PermissionMode 扩展
    Cordis-->>Catalog: 当前可用模式集合变化
    Session->>Catalog: get_permission_modes
    Catalog-->>Session: 返回包含新模式的列表
    Session->>Session: set_session_permission_mode(新 mode_id)
```

新增模式仅实现 PermissionMode 并按 Cordis 规范声明贡献，权限编排器不增加名字分支。提供方的加载/替换/卸载及扩展撤销由 Cordis 处理；业务不另定义 register/replace/unregister 的运行时协议。

新模式出现不自动切换会话。模式不可用时返回 ModeUnavailable，不静默选择更宽松模式。会话显式选其他模式可以恢复；旧模式不可调用时不强求调用旧 on_exit，新的 on_enter 接收 previous_available=false，并初始化目标模式的私有状态。

同会话业务变更串行化，hooks 只计算候选状态，不能执行不可逆 I/O。提交时复核 session revision、目标模式当前可用性和 state_schema；失败丢弃候选状态，返回 StateConflict/ModeStateIncompatible。普通同模式、同状态格式的选择幂等；需要恢复的会话不能因名字相同而跳过初始化。

compare_and_set_session_permission_mode 在业务状态事务内核对 expected_revision，保存 command_key 回执；同键同内容重放，同键异内容冲突。此版本是会话业务数据版本，不是插件加载代次。

模式提供方变化后的调用生存期和引用有效性遵循 Cordis 契约；业务只判断模式是否可用、会话数据是否兼容。

### D1-6. 动态规则数据与匹配算法

```mermaid
classDiagram
    class PermissionPolicy {
        <<interface>>
        snapshot(scope)
    }
    class EvaluatePermissionRules
    class ManagePermissionRules {
        snapshot(scope)
        update_permission_rules(scope, expected_revision, changes)
        grant_permission_rules(scope, command_key, rules)
    }
    class RuleMatcher {
        <<interface>>
        compile(spec)
        evaluate(compiled, eval)
    }
    PermissionPolicy <|.. EvaluatePermissionRules
    EvaluatePermissionRules --> ManagePermissionRules
    ManagePermissionRules --> RuleMatcher
```

```rust
struct RuleSpec {
    id: RuleId,
    matcher_id: MatcherId,
    behavior: RuleBehavior,
    parameters: JsonValue,
}
trait RuleManagement {
    async fn get_permission_rules(&self, scope: RuleScope) -> Result<RuleSetView>;
    async fn update_permission_rules(&self, scope: RuleScope,
        expected_revision: RuleRevision, changes: Vec<RuleChange>)
        -> Result<RuleRevision>;
    async fn reload_permission_rules(&self, scope: RuleScope, expected_revision: RuleRevision)
        -> Result<RuleRevision>;
    async fn grant_permission_rules(&self, scope: RuleScope,
        command_key: IdempotencyKey, expected_revision: RuleRevision,
        rules: Vec<RuleSpec>) -> Result<RuleGrantReceipt>;
}
trait RuleMatcher: Send + Sync {
    fn descriptor(&self) -> MatcherDescriptor;
    fn compile(&self, spec: &RuleSpec) -> Result<CompiledRule>;
    async fn evaluate(&self, rule: &CompiledRule, eval: &Evaluation)
        -> Result<RuleMatch>;
}
```

增加一条已有类型规则：调用 update_permission_rules(Add)，只更新数据。增加一种算法：实现 RuleMatcher，通过 Cordis 声明能力；规则组件按 matcher_id 查找使用。整个规则系统也是通过 Cordis 接入的 PermissionPolicy 贡献。

GetPermissionRuleMatcher 仅提供业务查询。matcher 的加载卸载、调用引用和资源有效性不由规则组件自行管理。

### D1-7. 规则业务事务与快照

同一 RuleScope 的写入串行化：检查 expected_revision → 在副本应用整批变更 → 校验匹配器和编译规则 → Store 事务提交 → 整体发布新规则版本 → 发业务变更通知。任何校验/存储失败不发布半批数据。并发写入旧版本返回 RevisionConflict。

CompiledRuleSet 固定完整业务规则数据、matcher_id 及编译格式，不混用半套更新。RuleMatcher 的业务描述声明支持的编译格式；当前能力不能解释快照格式时返回 MatcherIncompatible，调用不可用时返回 MatcherUnavailable，均不跳过规则。算法语义变化需验证并重新编译受影响规则后整体发布；不兼容时明确失败，不把无法匹配的规则当作不存在。处理器服务如何保持有效由 Cordis 负责，规则快照不保存调用许可。

grant_permission_rules 在同一业务事务中更新规则和命令回执。同键同内容重放原回执，同键异内容冲突；用户之后删除规则不删除对应历史回执，旧授权重试不能恢复已删除规则。通用回执保留配置由装配层对齐审批的业务窗口，规则仓库不导入审批类型。

本批使用 MemoryRuleStore，并保留可替换 RuleStore；ToolNameEquals/InputFieldEquals 用于验证扩展机制。真实命令/路径语法和来源优先级后续逐项设计。通知失败不回滚已提交业务数据。

### D1-8. 剥离规则

```text
通过 Cordis 移除规则贡献
  → 基座当前扩展视图不再包含 EvaluatePermissionRules
  → 新的业务评估集合不包含规则
  → 模式判断与权限三态输出继续工作
```

插件装卸与资源处理由 Cordis 完成，业务不手写“撤回、排空、释放”的运行时流程。规则管理入口随规则能力是否可用而展示。若配置中仍要求规则策略但其调用不可用，返回错误，不能当作已主动取消规则配置。

删除规则实现/装配配置无须修改 EvaluatePermission、模式实现、工具三分支或审批核心。

### D1-9. 与 Cordis 的边界及前置条件

| Cordis 负责 | 权限/审批业务负责 |
|---|---|
| 插件加载、替换和卸载 | 模式判断、会话选择与状态格式 |
| 扩展/服务注册撤销和可调用引用 | 按业务 ID 查询可用策略 |
| 在途调用、受管任务、资源清理 | 规则数据事务、版本与业务幂等 |
| 生命周期回调触发和执行管理 | Pending 取消、效果结果与到期语义 |

业务适配入口只按基座规范声明服务、扩展、业务处理函数和关闭回调，不实现服务身份判断、控制句柄、调用许可或通用任务管理。业务数据版本仍保留，它们用于防止规则/会话状态并发写入覆盖。

需对接确认的基座能力包括可用扩展视图与变化通知、合法服务调用、受管异步操作及生命周期回调。特别是“Reply 调用者断开后已接受效果仍受管理、关闭时可靠处理未完成操作”，需要由 Cordis 的任务契约承诺；当前通用任务接口的简单取消行为不能直接等同于该承诺。

若现有基座能力不满足，单列 Cordis 前置任务；本业务 change 不通过自建工作任务管理器或直接启动脱管任务来补齐。基座能力未确认前，不宣称整个联合计划已经具备执行条件。

### D1-10. 独立审批公共契约

审批接口：create_permission_ask、get_permission_ask、get_pending_permission_asks、reply_permission_approval、wait_permission_approval、cancel、cancel_scope_permission_asks。精确状态与存储行为见 approval-design.md。

权限只返回三态。外部调用方消费结果，需要确认时另行创建审批并等待；本批不实现工具侧衔接。Once/Always/Reject 均由审批处理；Always 经业务效果扩展应用规则或模式变更，审批核心不写规则。

### D1-11. 扩展示例

```text
新增 CustomMode：
  实现 PermissionMode
  → 提供方按 Cordis 规范声明该扩展
  → 基座完成接入，业务列表可查询
  → session.set_session_permission_mode("custom")

新增规则：
  rule_management.update_permission_rules(scope, revision, Add(rule))

新增长期授权方式：
  实现 ApprovalEffectHandler
  → 按 Cordis 规范声明扩展
  → 新审批业务计划引用 handler_id 与计划格式
```

示例表达业务装配关系，不定义新的 Cordis API。各提供方的装卸、注册资源和引用清理由基座处理。

### D1-12. 两插件联合装配

| 插件 | 业务入口与提供能力 | 不依赖 |
|---|---|---|
| PermissionEvaluatePlugin | 当前发布会话权限服务；事件监听与编排器接线待上游契约 | 审批核心 |
| PermissionApprovalPlugin | PermissionApprovalService、审批状态、效果业务处理 | 权限/规则实现 |

两个插件仍位于同一既有 L2 crate，入口分别为 plugin/permission_evaluate.rs 和 plugin/permission_approval.rs；保留旧 PolicyPlugin/RuntimeApprovalPlugin。组合根使用 Cordis 装配两个插件，不由业务代码实现加载器或彼此嵌套启动。

Always 的 RuleGrantEffect/SessionModeGrantEffect 是独立业务桥接，通过公共端口调用。它们可用与否不成为两个主插件之间的隐含必需依赖。

### D1-13. 外部调用方边界与交付范围

目标接入层应将真实上游事件映射到内部 FrozenToolCall，再把内部三态转换到真实 waterfall 输出。当前 PermissionCheck 只是本地候选事件，PermissionEvaluatePlugin 不注册其监听；事件类型、名称、字段和输出均未与上游确认。调用方需要审批时，通过 PermissionApprovalService 独立调用 create_permission_ask、reply_permission_approval、wait_permission_approval 等方法；Ask 插件从该服务入口开始处理请求。公开状态事件用于通知已提交事实，私有 ProcessEffect 事件用于已接受的长期效果处理。

TODO(权限请求映射/权限会话初始化)：权限模块管理自己的会话权限状态，内部逻辑根据 scope（含 sessionId）查找当前模式；真实事件如何形成 scope、谁初始化会话及选择初始模式、何时清理仍待接入约定。Ask 模块管理请求状态和长期效果。原操作的参数捕获、绑定验证、执行、取消衔接与执行幂等属于外部调用方。

TODO(权限返回映射/权限事件生命周期/权限审批衔接)：三态与错误的输出包装、next 续链、路由/监听范围、超时取消，以及 Ask 的身份/关联键/摘要/Always 计划生成均待确认；输入字段和 JSON 参数解析仅为内部草案及参考算法。完整待确认清单见 docs/permission-framework.md 的“上游权限事件待接入”。

当前测试直接装配内部编排器并调用真实会话服务，不能证明生产事件已接入。候选事件的回归只确认插件不会误处理它。后续按真实契约补充映射和返回协议验收。

本批不交付工具侧代码或工具联合测试。旧同步 invoke、Gateway 与 Turn 持久恢复链不在迁移范围。

## Risks / Trade-offs

- 业务依赖 Cordis 扩展视图与调用契约；缺少能力时列为基座前置项，不能在业务中复制运行时。
- 模式不可用、规则匹配能力缺失或业务格式不兼容时明确失败；主动去掉规则贡献与意外调用失败须区分。
- 会话与规则版本仅保证对应业务数据的原子变更，不宣称跨多个业务存储的全局事务。
- Always 可能已批准本次而长期效果失败或未知；API 必须把两个事实分开返回。
- 本轮纯内存不提供审批跨重启恢复；长期授权已生效的业务数据不因审批记录丢失自动撤销。

## Open Questions

所需 Cordis 扩展发现/调用、定时和受管异步能力已在任务 1.0 对接确认。已接受效果不随 Reply 调用方断开丢失及关闭后的业务状态由本批回归覆盖。主设计 D1-9 保留为基座依赖边界，后续基座缺口另行设计和交付。

权限事件接入及其连带映射等待上游契约，不计为已完成；具体 TODO 和后续任务见 D1-13 与 tasks.md::1.19。

六种具体模式、真实命令/路径语法与来源优先级、公开 HTTP/SSE 及旧 Turn/Gateway 迁移继续逐项设计。工具侧接入不在本批交付范围。

## Test Design

### 测试策略

从公开业务接口和真实 Cordis 构造场景，类型为 sdv；不重复验证基座注册所有权、服务代次或资源排空机制。Clock、ID、模式、效果结果和 Store 故障由 tests/support 控制。表中每个 Scenario 与规格同名；基座前置能力必须先确认，不能用 mock 绕过。

### Spec → Test 映射

| 规格 / Scenario | 最小前置 | Test Function | Type | 期望值与依据 |
|---|---|---|---|---|
| permission-framework / Rules are absent | 模式分别投 Allow/Deny/Ask/Abstain，零扩展 | `sdv_no_rule_dependency` | sdv | Allow/Deny/Ask/Ask [design.md:203-225] |
| permission-framework / Rules are installed | 当前模式 Allow，扩展投 Deny/Ask/Abstain | `sdv_policy_reducer` | sdv | Deny/Ask/Allow [design.md:203-225] |
| permission-framework / Rule contribution is removed | Cordis 视图已不含 EvaluatePermissionRules，开始新请求 | `sdv_remove_rule_contribution` | sdv | 新请求不调用规则，模式继续 [design.md:315-327] |
| permission-framework / Confirmation is required | 模式 Ask，无审批插件 | `sdv_permission_ask_only` | sdv | 直接 Ask，无 request_id 或等待 [design.md:343-348] |
| permission-framework / Immediate outcome | 模式 Allow/Deny，空扩展 | `sdv_policy_reducer` | sdv | 分别 Allow/Deny，无审批调用 [design.md:203-225] |
| permission-framework / Mode uses only the tool name | 模式只读 tool_name，工具无专门解析器 | `sdv_name_only_mode` | sdv | 可返回该模式的 Allow [design.md:150-202] |
| permission-framework / Custom mode is registered | Cordis 提供 customer-review 并显式选择 | `sdv_custom_mode_live` | sdv | 调用该模式，无固定模式名分支 [design.md:150-202] |
| permission-framework / Mode registered during operation | s1=m1，Cordis 接入 m2 | `sdv_register_mode_live` | sdv | 列表有 m2，s1 仍为 m1 [design.md:226-250] |
| permission-framework / Selected mode removed | 会话选择 m1，当前能力视图已不含 m1 | `sdv_remove_selected_mode` | sdv | ModeUnavailable，不自动切到其他模式 [design.md:226-250] |
| permission-framework / Selection after mode removal | m1 已不可用，会话显式选择可用 m2 | `sdv_remove_selected_mode` | sdv | 不调用不可用 m1；m2 初始化成功后恢复 [design.md:226-250] |
| permission-framework / Concurrent session selection | 两个会话变更读取 revision7，并在 hooks 后竞争提交 | `sdv_session_selection_conflict` | sdv | 一次提交 revision8，另一次 StateConflict，不覆盖新状态 [design.md:226-250] |
| permission-framework / Incompatible mode state | 会话状态格式 v1，当前模式只支持 v2 | `sdv_mode_state_incompatible` | sdv | ModeStateIncompatible，原会话状态不变 [design.md:226-250] |
| permission-framework / Vote combinations | 四种 vote × 四种 vote 的全部16对 | `sdv_policy_reducer` | sdv | 字面结果逐格符合 D1-4 完整表 [design.md:203-225] |
| permission-framework / Configured policy unavailable | 配置要求 policy-x，Cordis 调用该策略失败 | `sdv_policy_unavailable` | sdv | 返回错误，不使用少一个策略的结果 [design.md:203-225] |
| permission-framework / Approval plugin is absent | 真实会话服务与自定义模式，直接构造内部编排器 | `sdv_permission_independent` | sdv | 内部可返回 Allow/Deny/Ask [design.md:369-379] |
| permission-framework / Upstream event contract is unconfirmed | 挂载真实权限插件后发送本地候选事件 | `sdv_permission_event_pending` | sdv | 不被接管，落到调用方未接入错误 [design.md:380-391] |
| permission-rule-extension / Rule component installed or removed | Cordis 可用贡献集合先含后不含 EvaluatePermissionRules | `sdv_remove_rule_contribution` | sdv | 新评估相应包含/不含规则，无核心修改 [design.md:315-327] |
| permission-rule-extension / Add a data rule | revision7，已有 matcher，Add有效规则 | `sdv_add_rule_live` | sdv | revision8，新快照命中 [design.md:251-304] |
| permission-rule-extension / Conflicting writes | 两个写者 expected_revision7 | `sdv_rule_revision_conflict` | sdv | 一次成功，另一次 RevisionConflict [design.md:305-314] |
| permission-rule-extension / Invalid batch | 批次一条有效、一条未知 matcher | `sdv_rule_batch_atomic` | sdv | 均不发布，仍revision7 [design.md:305-314] |
| permission-rule-extension / Persistence fails | Store事务返回错误 | `sdv_rule_store_failure` | sdv | 内存旧快照和revision不变 [design.md:305-314] |
| permission-rule-extension / New matching algorithm | 注册新 matcher 并添加引用规则 | `sdv_matcher_extension` | sdv | 调用该 matcher，无核心修改 [design.md:251-304] |
| permission-rule-extension / Referenced matcher unavailable | 有效规则引用 matcher-x，其当前调用不可用 | `sdv_matcher_unavailable` | sdv | MatcherUnavailable，不跳过规则 [design.md:305-314] |
| permission-rule-extension / Rules change during evaluation | A取得v7，发布v8，再开始B | `sdv_rule_snapshot` | sdv | A全v7，B全v8 [design.md:305-314] |
| permission-rule-extension / Matcher semantics incompatible | 规则快照编译格式 v1，当前 matcher 只支持 v2 | `sdv_matcher_compatibility` | sdv | MatcherIncompatible；重编译失败不发布半批规则 [design.md:305-314] |
| approval-service / Independently mounted approval | 仅挂 PermissionApprovalPlugin | `sdv_ask_independent` | sdv | Create/get/list可用 [approval-design.md:73-104] |
| approval-service / New instance after restart | 新建空内存后端，查询原后端请求 ID | `sdv_ask_memory_reset` | sdv | NotFound，不恢复旧请求 [approval-design.md:206-217] |
| approval-service / Request creation | 有效scope、关联、展示、timeout | `sdv_ask_create_idempotent` | sdv | Pending/revision0，返回新ID [approval-design.md:105-143] |
| approval-service / Equivalent creation retry | 同scope/key与相同完整请求重试 | `sdv_ask_create_idempotent` | sdv | 同ID，created=false，无第二事件 [approval-design.md:105-143] |
| approval-service / Conflicting creation retry | 同scope/key，不同绑定或展示 | `sdv_ask_create_conflict` | sdv | IdempotencyConflict，记录数不增 [approval-design.md:105-143] |
| approval-service / Creation retry after handler retirement | 原请求保留；handler已不可用或创建容量满，再等价Create | `sdv_ask_create_idempotent` | sdv | 同ID/当前状态，不重新校验handler或分配新容量 [approval-design.md:283-321] |
| approval-service / Scope isolation | 换subject/workspace/session查询同ID | `sdv_ask_scope_isolation` | sdv | NotFound，无内容 [approval-design.md:73-104] |
| approval-service / Single request approval or rejection | Pending分别收到Once/Reject | `sdv_ask_reply_choices` | sdv | Approved/Rejected [approval-design.md:228-282] |
| approval-service / Complete state and command matrix | 五状态×Once/Always/Reject/Cancel/Expire | `sdv_ask_state_matrix` | sdv | 逐格符合A8，无终态反转 [approval-design.md:228-282] |
| approval-service / Equivalent reply retry | 成功命令以相同command_id/payload重试 | `sdv_ask_reply_replay` | sdv | 原决定标识稳定，view最新，applied=false/replayed=true，不重复效果 [approval-design.md:228-282] |
| approval-service / Replay after effect completion | Always接受revision1，效果完成revision2，再同cmd重试 | `sdv_ask_reply_replay` | sdv | 决定accepted_revision仍1，view含revision2真实效果 [approval-design.md:228-282] |
| approval-service / Conflicting reply command | 相同command_id换choice/message | `sdv_ask_reply_replay` | sdv | IdempotencyConflict [approval-design.md:228-282] |
| approval-service / Competing terminal commands | Pending并发Reply/Cancel/Expire | `sdv_ask_terminal_race` | sdv | 仅一次首次迁移，到期不批准 [approval-design.md:228-282] |
| approval-service / Reply after waiting starts | wait已建立，再Reply Once | `sdv_ask_waiter` | sdv | 观察Approved，查询同版本 [approval-design.md:144-195] |
| approval-service / Reply before waiting starts | 先Reply Once，再wait | `sdv_ask_reply_before_wait` | sdv | 立即Approved，不等待新通知 [approval-design.md:144-195] |
| approval-service / Multiple waiters | 两个wait丢弃一个后Reply | `sdv_ask_multiple_waiters` | sdv | 另一个完成，请求未被自动取消 [approval-design.md:144-195] |
| approval-service / External event delivery fails | EventSink失败，本地Reply提交 | `sdv_ask_event_failure` | sdv | 查询/本地wait仍见提交结果 [approval-design.md:144-195] |
| approval-service / Deadline reached | now等于/超过deadline，再Reply/Cancel/get/wait | `sdv_ask_deadline_boundary` | sdv | 请求Expired；新命令AlreadyFinalized(Expired)，查询/等待见Expired [approval-design.md:228-282] |
| approval-service / Request cancellation | Pending发Cancel，再尝试Reply | `sdv_ask_terminal_race` | sdv | Cancelled，Reply不能改终态 [approval-design.md:228-282] |
| approval-service / Capacity boundary | 各容量限制内/恰上限/超上限，0或过大timeout | `sdv_ask_limits` | sdv | 合法边界接受，非法/超限明确错误 [approval-design.md:196-205] |
| approval-service / Terminal retention ends | 决定/效果完成后超retention，保留观察快照 | `sdv_ask_retention` | sdv | 新查询NotFound，已有观察不挂起 [approval-design.md:196-205] |
| approval-service / Plugin retirement | Pending 请求与 wait 已存在，Cordis 触发业务关闭回调两次 | `sdv_ask_close_pending` | sdv | Cancelled；观察者完成，仅一次终态事件 [approval-design.md:206-217] |
| approval-service / Always is not offered | 无有效always_plan的Pending请求 | `sdv_ask_always_unoffered` | sdv | InvalidChoice，仍Pending [approval-design.md:228-282] |
| approval-service / New effect handler | Cordis 接入新 handler，新 Create 引用相应计划 | `sdv_ask_effect_extension` | sdv | 提供 Always，处理函数一次，无状态机修改 [approval-design.md:283-321] |
| approval-service / Handler plan compatibility | 冻结 v1 计划，当前同 handler_id 分别支持/不支持 v1 | `sdv_ask_plan_compatibility` | sdv | 支持则原参数/范围不变；不支持则 NotApplied、effective Once [approval-design.md:283-321] |
| approval-service / Effect applied | Always+handler返回Applied | `sdv_ask_always_applied` | sdv | Approved/effectiveAlways，无重复效果 [approval-design.md:322-355] |
| approval-service / Effect not applied | Always+handler明确NotApplied或未启动已不可用 | `sdv_ask_always_downgrade` | sdv | Approved/effectiveOnce/downgraded=true [approval-design.md:322-355] |
| approval-service / Effect outcome unknown | handler无法判断提交是否完成 | `sdv_ask_always_unknown` | sdv | 本地I/O结束后OutcomeUnknown，effective未确定，不伪报降级 [approval-design.md:322-355] |
| approval-service / Reply caller disconnects | Always 决定及效果记录已提交，Reply 调用方断开后同命令重试 | `sdv_ask_always_reply_disconnect` | sdv | 同 effect_id，仅一条效果；Cordis 受管处理结果可查询 [approval-design.md:322-355] |
| approval-service / Effect still pending | Approved/effectPending时调用wait | `sdv_ask_wait_effect` | sdv | 仍Pending等待，效果结束才返回 [approval-design.md:322-355] |
| approval-service / Effect processing deadline | 效果领取与到期竞争；已开始效果的本地操作尚未结束 | `sdv_ask_effect_deadline` | sdv | 未领取效果 NotApplied 且不执行；已开始的效果待基座确认结束后归档 [approval-design.md:322-355] |
| approval-service / Rule grant retry | 同effect同payload重试；授权规则后来已删除 | `sdv_rule_grant_idempotent` | sdv | 返回原回执，不重复/恢复规则；异payload冲突 [approval-design.md:283-321] |
| approval-service / Mode selection changed | 创建计划后用户切换session mode revision | `sdv_mode_grant_conflict` | sdv | NotApplied，不覆盖用户新选择 [approval-design.md:283-321] |
| Review Focus / RF1 | Always 已提交后 Reply 断线/重试，效果提交结果未知 | `sdv_ask_always_reply_disconnect`、`sdv_ask_always_unknown` | sdv | 只一条效果记录；完成后准确报告未知，不虚假降级 [approval-design.md:322-355] |
| Review Focus / RF2 | Cordis 两次触发关闭业务回调，记录仍 Pending | `sdv_ask_close_pending` | sdv | 一次 Cancelled 迁移与事件，本地观察完成 [approval-design.md:206-217] |
| Review Focus / RF3 | 无规则，或已配置策略调用失败 | `sdv_no_rule_dependency`、`sdv_policy_unavailable` | sdv | 无规则仍能裁决；配置策略失败不静默放行 [design.md:203-225] |
| Review Focus / RF4 | 规则批次部分无效/Store失败，旧 grant 在用户删规则后重试 | `sdv_rule_batch_atomic`、`sdv_rule_store_failure`、`sdv_rule_grant_idempotent` | sdv | 不发布半套规则；旧回执不能恢复用户已删规则 [design.md:305-314] |

## Review Focus

1. RF1：Always 已提交后 Reply 断线/重试或效果无法确认：只有一条效果记录，结果未知不伪报成功/干净降级。测试见映射，由任务 1.8/1.9 负责。
2. RF2：Cordis 重复触发审批关闭业务回调：Pending 只迁移一次，观察者醒来；基座任务和服务清理由 Cordis 自身验证。测试见映射，由任务 1.10/1.11 负责。
3. RF3：规则缺席与配置策略不可用：前者仍能裁决，后者明确失败，不把失败当作取消配置。测试见映射，由任务 1.2/1.3 负责。
4. RF4：规则批次部分无效、存储失败、删除授权规则后的旧效果重试：不发布半套数据，不恢复用户已删规则。测试见映射，由任务 1.4/1.5/1.8/1.9 负责。

## Validation

实施与范围调整后运行受影响包检查、OpenSpec 严格校验、场景/任务/文件映射、设计引用和残留表述检查。验证两个插件的业务能力，不包含工具侧联合验收：

```powershell
cargo fmt -p core-contracts -p core-services -p codeagent-plugin-authorization-and-approval -- --check
cargo check -p core-contracts -p core-services -p codeagent-plugin-authorization-and-approval --all-targets --locked
cargo test -p core-contracts -p core-services -p codeagent-plugin-authorization-and-approval --all-targets --locked
cargo clippy -p core-contracts -p core-services -p codeagent-plugin-authorization-and-approval --all-targets --no-deps --locked -- -D warnings
python -B scripts/check_test_layout.py
python -B scripts/check_plugin_boundaries.py
python -B scripts/check_ssot_layout.py
python -B scripts/generate_core_plugin_catalog.py --check
openspec validate permission-framework-p1 --strict
```

若实际实施超出本业务写集，先修订设计并补相称回归。Cordis 本体缺口须另立任务，接口/行为变化遵循仓库 API 审查与文档生成流程。

清理审查：撤回工具接入文件及其联合测试、专用调用摘要方法、工具衔接 capability 和任务/映射；保留权限与 Ask 业务回归、旧恢复链资料和其他未完成 change，不另建备份或平行报告。
