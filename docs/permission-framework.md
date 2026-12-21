# 权限相关代码阅读指引

**设计文档（已实施）**：[会话权限模式模块详细设计](../openspec/changes/session-permission-mode-p1/design.md)、[权限决策一期设计](../openspec/changes/permission-decision-p2-p4/design.md)。本页描述当前代码的结构和接入状态。

这份指引按“先看入口，再看判断流程，最后看规则与审批”的顺序阅读。当前交付是两个独立插件：会话权限模式、规则判断、六种模式、系统白名单和路径安全、四层编排、审批流程，以及五个 `permission.*` 事件。配置模块已经接入；会话元数据、会话工作目录和真实工具事件仍然待接入。

**当前状态：工具运行时的执行前事件和询问事件已经接入。** 权限插件监听 `tool.execute.before` 做权限判断，审批插件监听 `tool.execute.ask` 等待用户回复。仓库里的工具插件目前还没有实现发出这两个事件的运行时宿主，联调时由工具模块接通。

- [建议阅读顺序](#建议阅读顺序)
- [权限判断怎么走](#权限判断怎么走)
- [权限模式和会话状态](#权限模式和会话状态)
- [权限规则怎么接入](#权限规则怎么接入)
- [创建询问与处理审批](#创建询问与处理审批)
- [完整文件清单](#完整文件清单)
- [上游权限事件待接入](#上游权限事件待接入)

权限与审批属于业务插件，协议和实现放在同一个插件 crate 里：权限相关的协议在权限插件的 `src/contracts/`，审批相关的协议在审批插件的 `src/contracts/`，都不单独放进 `crates/core/contracts/`，也不进入独立契约仓 CodeAgentContracts。

权限和审批是两个独立的插件 crate，都在 `crates/core/plugins/agent-permissions-and-security/` 下：`permission` 是权限插件，`permission-approval` 是审批插件。两个插件的协议部分各自放在自己的 `src/contracts/` 里，审批插件引用权限插件。主干原有的 `authorization-and-approval` 和 `security-checks` 保持不变。

## 建议阅读顺序

先读下面这些文件就能掌握主要流程；mod.rs、依赖配置和测试辅助可以最后看。

| 顺序 | 文件 | 先看什么 |
|---|---|---|
| 1 | [plugin/permission_evaluate.rs](../crates/core/plugins/agent-permissions-and-security/permission/src/plugin/permission_evaluate.rs) | apply 当前创建了什么服务；中文 TODO 明确哪些还没有接上。 |
| 2 | [permission_evaluate/evaluate_permission.rs](../crates/core/plugins/agent-permissions-and-security/permission/src/permission_evaluate/evaluate_permission.rs) | evaluate_permission 如何组织一次权限判断。 |
| 3 | [permission_evaluate/session_permission_mode.rs](../crates/core/plugins/agent-permissions-and-security/permission/src/permission_evaluate/session_permission_mode.rs) | get_session_permission_mode 从本插件自己的状态表读取什么。 |
| 4 | [permission_evaluate/get_permission_check_rules.rs](../crates/core/plugins/agent-permissions-and-security/permission/src/permission_evaluate/get_permission_check_rules.rs) | 如何取得本次要执行的检查项并确认必需项存在；没有检查项时返回空列表。 |
| 5 | [permission_evaluate/check_permission_path_safety.rs](../crates/core/plugins/agent-permissions-and-security/permission/src/permission_evaluate/check_permission_path_safety.rs) | 模式判断放行后，路径安全检查在什么情况下把结果改为拒绝或询问。 |
| 6 | [permission_mode.rs](../crates/core/plugins/agent-permissions-and-security/permission/src/contracts/permission/permission_mode.rs) | 具体权限模式需要实现哪些方法；六种内置模式在插件的 `src/permission_modes/` 下。 |
| 7 | [permission_rules/evaluate_permission_rules.rs](../crates/core/plugins/agent-permissions-and-security/permission/src/permission_rules/evaluate_permission_rules.rs) → [permission_rules/manage_permission_rules.rs](../crates/core/plugins/agent-permissions-and-security/permission/src/permission_rules/manage_permission_rules.rs) | 可选规则如何参与判断、如何更新数据。 |
| 8 | [permission_approval/service.rs](../crates/core/plugins/agent-permissions-and-security/permission-approval/src/contracts/services/permission_approval/service.rs) → [permission_approval/create_permission_ask.rs](../crates/core/plugins/agent-permissions-and-security/permission-approval/src/permission_approval/create_permission_ask.rs) | 外部创建询问从哪里进入、如何校验和保存。 |
| 9 | [permission_approval/process_permission_approval.rs](../crates/core/plugins/agent-permissions-and-security/permission-approval/src/permission_approval/process_permission_approval.rs) → [permission_approval/state.rs](../crates/core/plugins/agent-permissions-and-security/permission-approval/src/permission_approval/state.rs) | 用户回复、等待和取消如何处理。 |
| 10 | [permission_approval/store/memory.rs](../crates/core/plugins/agent-permissions-and-security/permission-approval/src/permission_approval/store/memory.rs) → [permission_approval/effects.rs](../crates/core/plugins/agent-permissions-and-security/permission-approval/src/permission_approval/effects.rs) | 状态如何一次性提交，Always 的实际授权结果如何保存。 |

想看内部判断目前怎样调用，可读 [tests/support/permission_evaluate.rs](../crates/core/plugins/agent-permissions-and-security/permission-approval/tests/support/permission_evaluate.rs)。它直接组装 EvaluatePermission 并调用真实会话服务，不通过尚未确认的上游事件。

## 权限判断怎么走

内部入口是 `EvaluatePermission::evaluate_permission`，输入是 `FrozenToolCall`，输出是 `Result<PermissionDecision, PermissionError>`，三态为 Allow / Deny / Ask。

```text
evaluate_permission(request)
  → 按 sessionId 从本插件内存取得会话权限状态（当前模式、工作目录等）
  → 按 mode_id 找到当前 permission mode，检查状态格式和可用性
  → 系统白名单：路径命中 → 直接 Allow
  → 取得本次使用的检查项，执行规则判断 → 结果 A；A 为 Deny 时立即返回 Deny
  → 工具声明为只读且本次调用没有目标路径（不是文件操作）→ 直接 Allow，与模式无关
  → 当前 permission mode 根据结果 A 判断 → 结果 B
  → 路径安全检查（目录范围 → 点文件 → cd+git）→ 最终结果
```

路径安全检查分两类，与权限模式的关系不同：

- **拒绝类**在所有模式下生效：显式配置的 `External_directory_read` / `External_directory_write` / `Dotfile` 拒绝规则，以及内置的 cd+git 组合检查（先 cd 到允许目录之外、再执行 git）。
- **询问类**在 bypassPermissions 和 auto 模式下跳过：路径在允许目录之外、且未配置或配置为询问时，不改写模式的结论；`Dotfile` 配置为询问时同理。bypassPermissions 因此放行，auto 模式保留分类器的结论。其余四种模式按原结果询问。

cd+git 组合检查位于路径安全层，在模式判断之后执行：auto 模式下分类器仍会被调用，结论随后被改写为拒绝。

点文件检查只看显式配置的 `Dotfile` 规则：未配置或配置为允许时不改写模式的结论，配置为拒绝或询问时直接返回对应结果。它在所有模式下都生效，bypassPermissions 下写入点文件默认放行，配置了 `Dotfile` 询问规则时仍然询问。

规则是接入编排的一个可选检查项，编排不直接引用规则模块。一期只有规则这一个检查项，它的结果就是结果 A，不做合并；一个检查项都没有时结果 A 为 Ask。以后接入多个检查项时，多个结果如何处理需要另行设计。`merge_permission_results.rs` 已删除。

判断失败时返回错误，不会把失败当作 Allow。`evaluate_permission` 只给出结果，不创建询问、不等待用户，也不执行工具。

工具注册时声明为只读、且本次调用没有目标路径的调用（例如 `ToolSearch`、`AskUserQuestion`）不访问任何文件，不是文件操作：规则没有拒绝时直接 Allow，不再交给权限模式判断，因此在六种模式下结论一致。没有声明只读的调用不受影响；显式的拒绝规则仍然优先。

工具输入 `request.input` 是 JSON 对象，权限模块从中读取 `command`、`file_path`、`isReadOnly`、`resolvedFilePath`。`isReadOnly` 缺失时按写操作处理。

## 权限模式和会话状态

`PermissionMode` 是模式的接口，判断方法是 `evaluate_permission_mode`，入参 `Evaluation` 包含调用资料、会话状态、规则结果 A 和路径判断能力。六种内置模式在 `src/permission_modes/`，每种一个文件，由权限插件启动时注册：

| 模式 | 结果 A 为 Ask 时 |
|---|---|
| default | 只读且路径在允许目录内 → Allow；其余 Ask（没有目标路径的只读调用已在模式判断之前放行，见上） |
| plan | 只读 → Allow；写 → Deny |
| acceptEdits | 写且路径在允许目录内 → Allow；其余 Ask |
| bypassPermissions | Allow |
| dontAsk | Deny |
| auto | 调分类器；不可用时只读 Allow、写 Deny |

bypassPermissions 和 auto 模式不限定目录，访问允许目录之外的路径时按上表给出结果，不再被路径安全检查改成询问；其余四种模式访问允许目录之外的路径时，读取和写入都会询问用户。auto 模式的分类器通过 `AutoClassifier` 接入，目前还没有默认实现（见代码中的中文 TODO）。auto 模式下，`python`、`node` 等危险前缀的允许规则暂时停用；分类器连续拒绝 3 次或累计 20 次后改为 Ask。

`SessionPermissionMode` 是会话权限状态的实现，保存在插件内存里：

```text
sessionId（权限记录只按 sessionId 区分，一个会话一个权限模式；其他插件经 permission-contracts 的查询服务槽按 sessionId 读取）
  → 当前模式、模式状态、版本
  → 进入 plan 之前的模式
  → 会话路径缓存（工作目录、原始工作目录、依赖会话信息的白名单路径）
```

接口：

| 方法 | 作用 |
|---|---|
| `get_session_permission_mode(scope)` | 有记录原样返回；没有记录时读取已保存的模式，还没有则使用创建会话时指定的模式，都没有才用默认模式，并建立记录 |
| `set_session_permission_mode(ModeSelection::new(scope, mode))` | 有记录就切换，没有记录就以目标模式建立 |
| `set_session_permission_mode(ModeSelection::guarded(scope, mode, revision, command_key))` | 带版本检查的切换：记录必须存在且版本一致，同一命令重复提交返回第一次的结果；用于“始终允许”切换模式 |
| `restore_session_permission_mode(scope)` | 退出 plan 并恢复进入前的模式；没有记录时用 default |
| `remove_session_permission_modes(session_id)` | 会话销毁时删除该会话的全部记录 |

切换统一通过 `ModeSelection` 表达：不带版本检查时直接切换，带 `ModeSelectionGuard` 时先检查版本并按命令标识去重。

plan 模式的两个工具 `EnterPlanMode` 和 `ExitPlanMode` 由权限插件提供（`permission_evaluate/plan_mode_tools.rs`）：进入时把调用方所在的会话切换到 plan 模式，退出时恢复进入前的模式。会话取自工具运行时的调用上下文。这两个工具执行前不经过权限判断，也不需要审批；工具运行时已挂载、并且装配方通过 `PermissionConfig.tool_scope` 传入它的授权范围时，权限插件启动时用工具运行时通用的 `register` 登记这两个工具，停止时自动注销；没有传入授权范围时不登记。

查询和更新的顺序：

```text
查询会话权限模式
  → 内存里有记录：直接返回
  → 内存里没有：向会话元数据读取已保存的模式，有则建立内存记录并返回
  → 元数据里也没有：按新会话处理，使用配置里的默认模式（未配置或读取失败用 default），建立记录并保存到元数据

切换、恢复、带版本的切换
  → 先把新模式保存到会话元数据，保存成功后再更新内存并发出模式变化通知；保存失败时把错误返回给调用方，内存里的模式保持不变
```

配置读取已经通过配置模块的真实服务实现（见下面的“配置模块怎么接入”）。会话工作目录查询和会话元数据存储还没有可用的外部服务，目前由插件配置注入实现；真实服务的对接见代码里的中文 TODO。

## 权限规则怎么接入

```text
evaluate_permission
  → PermissionPolicy（可选检查项的统一接口）
      → EvaluatePermissionRules（规则检查项，判断时取齐三层规则）
          → ManagePermissionRules（规则数据、版本和有序判断）
              → RuleStore（存储）
              → RuleMatcher（匹配算法）
```

规则按归属分两组存放：进程级（内置规则）一份，工作区级（配置里的规则）按工作目录一份，另有会话级作用域留给运行时授权。判断时按“内置拒绝 → 用户拒绝 → 内置询问（可被覆盖）→ 用户询问 → 用户允许 → 默认询问”的顺序得出结果 A。内置询问规则在 bypassPermissions 模式下，或存在具体的内容级允许规则时被覆盖；`Bash(*)` 这类通配符允许不构成覆盖。Bash 和 PowerShell 的工具级允许规则不能放行任何调用。

规则字符串 `ToolName` 或 `ToolName(content)` 由 `parse_permission_rules.rs` 解析。内置匹配器：

| 匹配器 | 用途 |
|---|---|
| `tool_name_equals` | 工具级匹配，也用于 `External_directory_read`、`External_directory_write`、`Dotfile` 三个虚拟规则名 |
| `command_content` | Bash / PowerShell 的命令内容匹配，先拆子命令、去环境变量前缀、规范化 PowerShell 参数 |
| `file_path_content` | Read / Write / Edit / Glob / Grep 的路径匹配 |
| `input_field_equals` | JSON 顶层字段等值，保留作扩展示例 |

内置规则在 `builtin_permission_rules.rs` 里按类别和范围生成。命令语法分析使用 tree-sitter（`parse_permission_command.rs`）：按语法树拆分命令，并识别命令位置的 `cmd` 调用，包括 `bash -c "cmd /c dir"` 这类多层嵌套；引号文字里的 `cmd /c` 不算。

规则来源按配置模块的分层记录（用户配置记为用户规则，项目配置记为项目规则）。配置里的规则只在插件启动时加载一次，配置变更后重新加载需要接入配置模块的变更事件（见中文 TODO）。额外工作目录在每次判断时按会话的工作目录从配置读取，并加上只对该会话生效的会话级目录（见“额外工作目录怎么管理”）；审批等待超时和 bypass 禁用设置在插件启动时读取一次。

## 对外接口对照

权限和审批两个插件通过 Cordis 服务对外提供《权限与审批模块接口规格》里的接口。HTTP 层的请求和响应结构由 `core-openapi`、`core-wire` 里的定义负责，服务方法的入参和出参与它们一一对应。

| 接口 | 提供服务的插件 | 服务与方法 | 状态 |
|---|---|---|---|
| permission.list 查询待审批列表 | 审批 | `PermissionApprovalService::list_pending_permissions` | 已实现 |
| permission.reply 回复审批 | 审批 | `PermissionApprovalService::reply_permission` | 已实现 |
| permission.modes 可用权限模式 | 权限 | `ListAvailablePermissionModesService::list_available_permission_modes` | 已实现 |
| permission.rules.list 查询规则 | 权限 | `EditPermissionRulesService::list_permission_rules` | 已实现 |
| permission.rules.add 新增规则 | 权限 | `EditPermissionRulesService::add_permission_rule` | 已实现 |
| permission.rules.delete 删除规则 | 权限 | `EditPermissionRulesService::delete_permission_rule` | 已实现 |
| permission.explain 审批风险解释（仅 v2） | 审批 | `ExplainPermissionService::explain_permission` | 已实现 |
| 按会话统计待审批数量（内部） | 审批 | `PendingPermissionAsksService::count_pending_permission_asks` | 已实现 |

Agent Runtime 不读取审批记录，只监听通知事件：`permission.asked` 到达时把该会话实例切到 `pending`（对外 `requires_action`）；`permission.replied` 到达时通过上面这个内部服务查询会话剩余的待审批数量，归零才恢复运行。计数按会话聚合，同一会话的多条请求不会提前结束等待。

几条需要知道的行为：

- **回复审批**：重复回复同一个请求返回成功；请求不存在返回 404；请求已取消或过期返回 410；没有传回复决策时按拒绝处理；“始终允许”写入配置失败时降级为“允许一次”。
- **查询可用模式**：会话 ID、工作目录、工作空间 ID 都没有传时只返回 default 模式。
- **切换会话模式**：只传会话 ID；门控不通过时返回原来的模式，不返回错误。
- **规则增删查**：`directory` 和 `workspace` 都是可选项；只读来源返回 400，规则不存在返回 404。配置模块没有提供写附加配置（`additionalSettings`）的入口，往它写规则时按不可写来源返回 400。
- **工作目录的确定**：规格要求 `directory` 为空时取当前会话的工作目录，或用 `workspace` 反查。按工作空间 ID 反查目录目前没有来源，所以只传 `workspace`、不传 `directory` 的请求会返回 400，不会退回到别的目录。`directory` 和 `workspace` 都不传时使用默认工作目录；按当前会话取工作目录还没有来源，代码里标有 TODO。

- **审批风险解释**：接口是 `GET /api/v2/permission/{requestID}/explain`，默认开启；配置文件**顶层**的 `permissionExplainerEnabled: false` 关闭，放在 `permissions` 对象里不生效。解释由独立的解释组件生成：它自己声明模型服务依赖，因此模型服务在组件启动后才挂载、被替换或重新发布时都能继续使用，这些变化不会取消或重建待审批的审批请求。解释和 auto 模式的分类调用都使用模型侧解析出的小模型：每次调用前通过模型选择服务按 `Small` 角色查询模型，再把查到的模型传给模型调用；没有配置小模型时由模型选择服务自行回退，权限与审批不做额外处理。解释采用辅助调用，最长等待 480 秒；auto 模式的分类调用仍使用自己的 8 秒策略。
- **解释的返回**：生成解释不改变审批决定，也不执行工具。成功时返回 200、`success=true` 和 `explanation`。没有生成解释时返回 200、`success=false` 和固定的原因字符串：`permission.explain.disabled`（未开启）、`settings_unavailable`（读不到配置）、`request_not_found`（审批请求不存在）、`approval_unavailable`（审批服务暂时不可用）、`model_unavailable`（模型服务缺失或请求准备失败）、`model_failed`（模型调用出错）、`timeout`（超过等待上限）、`invalid_response`（模型回复不是约定的 JSON）、`internal_error`（未预期的内部错误）。原因里不包含模型原文、工具入参或本机路径。审批插件所在服务没有发布解释服务时返回 503。

  直接调用示例：

  ```sh
  curl -H "Authorization: Bearer <token>" \
    http://127.0.0.1:<port>/api/v2/permission/<requestID>/explain
  ```

  `<requestID>` 取自权限事件或待审批列表的 `id`。该接口只在 v2 提供并且仍标记为内部接口，调用方的等待时间需要覆盖 480 秒。

### 错误与 HTTP 状态码

`PermissionError::http_status()` 和 `ApprovalError::http_status()` 给出每个错误对应的状态码，HTTP 层可以直接使用。

| 状态码 | 触发场景 |
|---|---|
| 400 | 参数或规则格式错误；来源只读；回复的选择无效 |
| 404 | 请求或会话不存在；要删除的规则不存在 |
| 410 | 回复一个已取消或已过期的审批请求 |
| 500 | 配置或存储不可用；附加配置不可写；请求已回复且与之前的决定冲突；容量等内部限制 |

## 工具事件怎么接入

权限和审批两个插件监听工具运行时的两个事件，代码在 [handle_tool_execute_before.rs](../crates/core/plugins/agent-permissions-and-security/permission/src/permission_evaluate/handle_tool_execute_before.rs) 和 [handle_tool_execute_ask.rs](../crates/core/plugins/agent-permissions-and-security/permission-approval/src/permission_approval/handle_tool_execute_ask.rs)。

| 事件 | 监听的插件 | 做什么 |
|---|---|---|
| `tool.execute.before` 工具执行前 | 权限 | 把工具调用转成权限判断请求，判断后返回允许、拒绝或询问 |
| `tool.execute.ask` 需要询问用户 | 审批 | 创建审批请求并等待用户回复，再把结果返回给工具运行时 |

判断为“询问”时，权限插件只告诉工具运行时需要询问；随后工具运行时发出 `tool.execute.ask`，由审批插件等待用户。两个插件之间不直接调用。

工具调用里的调用 ID、会话 ID、调用主体、工具名和工具入参来自工具运行时的事件。工具版本在事件里没有，暂记为未知。测试见 [permission_tool_events.rs](../crates/core/plugins/agent-permissions-and-security/permission-approval/tests/permission_tool_events.rs)。

### 改写权限结论

其他插件可以基于权限插件的原始结论生成新结论：监听 permission.evaluate.decision 事件，参数是本次调用资料和当前结论，返回改写后的结论。权限插件在得出原始结论后、把它返回给工具运行时之前派发这个事件；	ool.execute.before 和 	ool.execute.ask 审批复核两条路径使用同一套改写。

事件类型是 [PermissionDecisionRewriteEvent](../crates/core/contracts/permission-contracts/src/decision_rewrite.rs)，参数里的结论是三态的 DecisionRewriteValue，字段与权限插件内部的 PermissionDecision 一致。它是 waterfall：多个监听器按顺序处理，每个监听器看到的是上游给出的结论；没有监听器或监听器原样返回时，结论不变。

这个事件不限制改写方向，可以把允许改成拒绝，也可以把拒绝改成允许。只应让受信插件监听它。改写失败时本次权限判断按失败处理，不会退回原始结论。测试见 [permission_decision_rewrite.rs](../crates/core/plugins/agent-permissions-and-security/permission/tests/permission_decision_rewrite.rs)。

#### 子代理：无人值守运行把询问改成拒绝

后台子代理、继承型 fork 与静默 fork 在派发返回之后继续运行，父回合已经收场，没有可以实时答复审批的调用方。子代理插件因此是这个事件的监听方之一：当它在自己的在途运行表里记着某个会话无人值守时，把该会话里工具调用的**最终** `Ask` 改成 `Deny`。实现在 [permission.rs](../crates/core/plugins/execution-and-scheduling/subagent/src/permission.rs)，判定数据在 [progress.rs](../crates/core/plugins/execution-and-scheduling/subagent/src/subagent/execution/task/progress.rs)。

- **按会话判定**：看这次调用来自哪个子会话，以及那次运行是同步（在父回合里等待）还是后台/fork；调用方本身无人值守时，它派发的同步子代理继承同一结论。未登记在表里的会话（主会话、团队成员、已收场的运行）不改写。
- **`permissionMode: bubble` 例外**：定义文件声明了 `bubble` 的子代理保留 `Ask`，它沿用调用方会话的权限模式运行、询问照常冒泡到父会话。`bubble` 只在 `agent.md` 定义里有效，不是第七种会话模式，也不作为派发覆盖；运行时的呈现快照与会话创建参数都不会出现它。
- **只改询问**：`Allow` 与已有的 `Deny` 原样返回；该监听注册在 waterfall 最外层（`prepend`），看到的是所有监听器处理后的结论，因此其他受信插件明确允许的调用不会被覆盖。
- **只覆盖权限结论**：这条改写作用于权限插件给出的结论。钩子等其他 `tool.execute.before` 策略产生的 `Ask` 在合并时仍可能留下（它们不经过这个事件）；权限插件自己的拒绝在合并时优先于钩子询问。
- **拒绝载荷**：保留原 `Ask` 的原因，追加一句固定说明，`code` 为 `subagent_unattended_denied`。这个码由子代理插件写入，不属于权限插件的 `denial_code` 列表（那组码描述权限插件自己按来源给出的拒绝）。
- **续命不改写**：恢复候选与 `SendMessage` 唤醒由宿主同步等待终态，视为有答复方。
- **收场即失效**：子代理运行收场时删除表项，同一会话之后的调用恢复按普通 `Ask` 处理。团队（Agent Team）不在这一策略范围内。

测试：改写规则在子代理插件的 `tests/unit/permission/tests.rs`，事件级行为在 [tests/plugin.rs](../crates/core/plugins/execution-and-scheduling/subagent/tests/plugin.rs)。

## 配置模块怎么接入

两个插件都把配置模块声明为可选依赖（`InjectSpec::optional`）：挂载了配置插件就通过它读取，没有挂载就使用插件自带的配置。

| 步骤 | 位置 | 做什么 |
|---|---|---|
| 登记配置项 | 两个插件的 `apply` | 向 `ConfigSchemaRegistry` 登记 `permissions`（开放对象）和 `permissionWaitTimeoutMs`；没有登记的配置项不会出现在读取结果里 |
| 读取配置 | [read_permission_settings.rs](../crates/core/plugins/agent-permissions-and-security/permission/src/permission_evaluate/read_permission_settings.rs) | `SettingsPermissionReader` 用 `SettingsProvider` 按工作目录读取合并后的配置和各层配置，转成 `PermissionSettings` |

读取的配置项：

| 配置项 | 用途 | 读取时机 |
|---|---|---|
| `permissions.defaultMode` | 新会话的默认模式；没有配置时用 `default`。写 `bypass` 与写 `bypassPermissions` 等价，TUI 的配置检查两种写法都接受；其他名称必须与模式 ID 完全一致，无法识别时退回 `default` | 每次为新会话建立记录时 |
| `permissions.allow` / `deny` / `ask` | 权限规则，保留配置分层对应的来源 | 插件启动时加载，配置变更时自动重新加载 |
| `permissions.additionalDirectories` | 额外工作目录；只接受绝对路径字符串，其余值不生效 | 每次权限判断 |
| `permissions.disableBypassPermissionsMode` | 禁用 bypass 模式 | 插件启动时读取，配置变更时更新 |
| `permissionWaitTimeoutMs` | 审批等待超时；没有配置或为 0 时永不超时 | 审批插件启动时读取一次 |

没有指定默认工作目录时，插件使用当前进程目录读取配置和加载规则，会话查询也使用同一个目录。验证方式是挂载真实配置插件的 [tests/permission_settings_integration.rs](../crates/core/plugins/agent-permissions-and-security/permission-approval/tests/permission_settings_integration.rs)。

## 额外工作目录怎么管理

额外工作目录是会话除了工作目录之外还允许读写的目录，由权限插件管理，会话模块不保存它。判断时的目录范围是会话工作目录、原始工作目录、各层配置里的额外工作目录和该会话的会话级目录的并集。

| 来源 | 怎么产生 | 生效范围 | 是否写入文件 |
|---|---|---|---|
| 配置 | 手工编辑用户级、项目级或本地级配置的 `permissions.additionalDirectories` | 用户级对该用户的所有会话；项目级和本地级对以该项目为工作目录的会话 | 是 |
| 会话级 | 创建会话时在请求里带 `additionalDirectories`，或调用添加接口时不选择持久化 | 当前会话 | 否 |
| 用户级配置 | 调用添加接口时选择持久化 | 该用户的所有会话 | 是，固定写入用户级配置 |

创建会话时带入的目录随 `session/created` 事件的请求参数转交给权限插件；请求里没有目录而带有父会话时，子会话继承父会话的会话级目录。会话级目录只保存在内存里，不写入配置文件和会话的持久化记录，会话关闭后清除，恢复会话时不会带回。CLI 的 `--print` 可以用 `--add-dir` 带入会话级目录。

接口如下，实现在 [additional_directories.rs](../crates/core/plugins/agent-permissions-and-security/permission/src/permission_evaluate/additional_directories.rs) 和 [write_additional_directories.rs](../crates/core/plugins/agent-permissions-and-security/permission/src/permission_evaluate/write_additional_directories.rs)，HTTP 入口在 [permission_http.rs](../crates/core/bootstrap/src/permission_http.rs)：

| 接口 | 作用 |
|---|---|
| `GET /api/v2/session/{sessionID}/working-directory` | 列出该会话当前生效的全部额外工作目录，每项带路径和来源 |
| `POST /api/v2/session/{sessionID}/working-directory` | 添加一个目录；请求里的 `persist` 为真时写入用户级配置，否则只对该会话生效 |
| `DELETE /api/v2/session/{sessionID}/working-directory` | 删除一个目录。请求里的 `persist` 不带或为假时只对该会话移除，不改动配置文件；为真时同时把用户级配置里的这个目录从配置文件里移除 |

三个接口都返回目录列表，每个目录带来源；查询返回当前列表，添加和删除返回的是操作后的列表。只对该会话移除一个配置里的目录时，配置文件和其他会话都不受影响，该会话的权限判断也不再使用这个目录。选择持久化删除而目录来自项目级或本地级等只能手工编辑的配置时，删除接口返回 400 并说明来源；目录不存在时返回 404。插件之间的调用使用 `AdditionalDirectoriesService`。

添加接口对目录做四步校验，与 `add-dir` 命令一致：路径为空、路径不存在或不可访问、路径存在但不是目录、目录已经包含在会话现有的工作目录之内。前三种和最后一种都返回 400，并在错误详情里给出对应的帮助消息，例如 `Path X was not found.`；校验失败时目录不会被登记，也不会发布 `working_directories.updated` 事件。只有存在、确实是目录且未被现有工作目录覆盖的路径才会登记成功。

Bash 命令不做目录范围判断，额外工作目录只影响带有目标路径的工具调用。

Read、Write、Edit 自己不检查目录，目标路径是否在允许目录之内只由这里的路径安全检查判断，所以额外工作目录对它们同样生效。

## 规则增删查怎么用

规则增删查是第二阶段的接口，实现在 [permission_rules/edit_permission_rules.rs](../crates/core/plugins/agent-permissions-and-security/permission/src/permission_rules/edit_permission_rules.rs)，读写配置在 [permission_evaluate/write_permission_settings.rs](../crates/core/plugins/agent-permissions-and-security/permission/src/permission_evaluate/write_permission_settings.rs)。只有配置模块的读写服务都可用时，插件才发布这个服务。

| 接口（`EditPermissionRulesService`） | 做什么 |
|---|---|
| `add_permission_rule` | 向可编辑的来源追加一条规则，规则先被解析校验，再写入配置文件 |
| `delete_permission_rule` | 按原始字符串精确匹配删除一条规则；规则不存在时返回 `RuleNotFound` |
| `list_permission_rules` | 查询指定工作目录下各配置来源里的规则，可以按行为过滤 |

- 可编辑的配置来源是用户配置、项目配置、项目本地配置。内置、命令行、斜杠命令的规则不能通过这个接口修改。
- 配置来源的每次增删都写入配置文件，随后重新加载该工作目录的规则并发送 `permission.rules_updated` 事件。
- “始终允许”批准后，审批插件通过同一个配置写入入口把允许规则写进配置文件。
- 配置文件被其他途径修改时，权限插件收到配置变更通知后自动重新加载规则。

### 会话级规则（只供插件之间调用）

三个接口都支持会话级规则：来源传 `session` 并带上 `session_id`，规则只保存在权限插件的内存里，对传入的会话立即生效，不写入配置文件。实现在 [permission_rules/session_permission_rules.rs](../crates/core/plugins/agent-permissions-and-security/permission/src/permission_rules/session_permission_rules.rs)。

- **只对内部开放**：SDK HTTP 接口 `permission.rules.*` 的入参没有会话 ID，来源里也没有 `session`，外部 SDK 和 HTTP 用户用不到会话规则。
- **按会话生效**：判断时只按 `sessionId` 取会话规则，同一个会话更换调用主体或工作区后规则仍然有效，其他会话看不到这些规则。
- **新增**：同一条规则已经存在时不重复添加；存在但行为不同时改为这次指定的行为。格式错误的规则会被拒绝。
- **删除**：按行为和规则原始字符串精确匹配，找不到时返回 `RuleNotFound`。
- **查询**：带上 `session_id` 时，先返回各配置来源的规则，再附上该会话的规则；行为过滤对两者都生效。不带 `session_id` 时只有配置规则。
- **优先级不变**：会话规则和配置规则、内置规则合并判断，任何一层的拒绝都优先，所以会话里的允许规则不能覆盖配置里的拒绝规则。
- **事件和清理**：通过接口增删会话规则会发送带 `sessionID` 的 `permission.rules_updated` 事件；会话关闭时权限插件清除该会话的全部规则，这次清除不发送事件。
- **校验**：`session` 来源必须带 `session_id`，其他来源不能带，会话 ID 不能是空白，否则返回参数错误。

底层服务 `RuleManagementService` 写入带会话 ID 的作用域时，同样按会话 ID 保存在内存里，不经过规则存储。验证方式是权限插件的 [tests/permission_session_rules.rs](../crates/core/plugins/agent-permissions-and-security/permission/tests/permission_session_rules.rs) 和审批插件的 `permission_settings_integration.rs`。

## 会话模块怎么接入

会话模块挂载后，权限插件自动使用它，代码在 [permission_evaluate/session_permission_adapters.rs](../crates/core/plugins/agent-permissions-and-security/permission/src/permission_evaluate/session_permission_adapters.rs)：

| 用途 | 使用的会话服务 | 说明 |
|---|---|---|
| 保存和读取会话的权限模式 | `SessionMetaService` | 用会话模块的元数据接口读写，键是 `(codeagent.permission, permission_mode)`，值是模式名称 |
| 查询会话的工作目录 | `SessionService` | 每次为会话建立权限记录时查询 |
| 会话销毁时清理权限记录 | `session/next/closed` 事件 | 删除该会话在内存里的权限记录 |

会话模块没有挂载时，权限模式只保存在插件内存里，工作目录使用默认工作目录。这部分还没有和真实的会话插件一起跑过测试。

反方向上，会话接口给出当前生效的模式，字段是契约里的 `permission_mode`：

- 会话对象（会话详情、列表、派生和回退的响应）直接读取会话元数据里的 `permission_mode`，字段名由共享契约的 `PERMISSION_MODE_META_NAME` 给出。会话插件因此不依赖权限插件，也不逐行查询。会话刚建立、权限插件还没有写入元数据时，或者值不是契约里的已知模式时，省略这个字段，值只保留在 `metadata` 里。
- 创建会话的响应向权限插件发布 `SessionPermissionModeQueryService` 查询，经共享契约的 `query_session_permission_mode` 调用；查询会建立会话的权限记录并把模式写入会话元数据。权限插件没有挂载或暂时无法回答时省略这个字段。

会话条目里创建时记录的模式不作为来源，它在切换后不会更新。验证方式是 [tests/integration/session_update_http.rs](../crates/core/bootstrap/tests/integration/session_update_http.rs) 和会话管理插件的 `tests/unit/codeagent/session_view/tests.rs`。

## 创建询问与处理审批

一期调整了三处审批行为（实现在 `src/permission_approval/`，测试在 `tests/permission_approval_reply.rs`）：

- 未配置超时时间时永不超时；配置为正数时按该值超时，配置为 0 也表示永不超时。插件配置里的 `ApprovalLimits.default_timeout` 优先；没有设置时读取配置项 `permissionWaitTimeoutMs`。
- 用户拒绝一个请求后，同一会话作用域内其他等待中的请求一并取消，并在 `cancelled_by` 里记录引起取消的请求；批准只影响当前请求。
- 同一会话连续超时 5 次后，等待结果的 `notes` 里附带“可能无人值守”的提示，用户正常回复后清零。

工具运行时的询问由 `handle_tool_execute_ask.rs` 里的 `HandleToolExecuteAsk` 处理：收到询问后创建审批请求并等待用户回复，再把结果映射为允许、拒绝、取消或不可用；同一次工具调用的重复询问共用一个审批请求。路由判断是同步的，不产生交互。工具模块的 `ToolAskHandlerPlugin` 还没有合并进本分支，合并后再把它的输入转换成 `ToolExecuteAskRequest` 并完成挂载（见代码中的中文 TODO）。

“始终允许”有两种效果：`SettingsRuleGrantEffect` 把规则写入配置文件并立即刷新内存里的规则，`SessionModeGrantEffect` 切换会话模式。前者通过权限插件的规则编辑服务 `EditPermissionRulesService` 完成，同一次调用里先写配置再刷新内存；规则编辑服务没有接入时记为“未生效”，本次批准仍然有效。两种效果由审批插件在启动时注册（`ApprovalConfig.register_builtin_effects`）。

实际对外入口是 [PermissionApprovalService](../crates/core/plugins/agent-permissions-and-security/permission-approval/src/contracts/services/permission_approval/service.rs)，接口定义是 [ManagePermissionApproval](../crates/core/plugins/agent-permissions-and-security/permission-approval/src/contracts/permission_approval/ports.rs)。创建询问和回复审批是两个不同操作。

```text
create_permission_ask
  → service.rs 转发
  → process_permission_approval.rs 委托创建
  → create_permission_ask.rs 校验、判重、校验 Always 计划、生成 ID、保存
  → 返回请求记录；发布“已创建”通知

reply_permission_approval
  → 检查回复权限和请求范围
  → store/memory.rs 在同一次存储操作中处理重试、到期和状态变化
      → 使用 state.rs 判断能否改变状态
      → 原子保存决定及必要的长期授权记录
  → Always 时交给 Cordis 受管回调处理
  → wait_permission_approval 等到决定与长期效果都结束
```

create_permission_ask.rs 是内部实现，外部仍通过服务方法进入。创建请求只是保存询问内容并发布通知，不等于已开发产品弹窗。真实工具事件到请求范围、操作关联和参数摘要的映射仍待接入。

用户选 Once，只批准这次请求；选 Reject，拒绝这次请求；选 Always，还会请求一个已提供的长期授权计划。**“审批已接受”和“长期授权已生效”是两个事实**：实际效果可以是 Applied、NotApplied 或 OutcomeUnknown，不能只看 Approved。

具体授权动作放在 permission_approval_effects：SettingsRuleGrantEffect 通过规则编辑服务写入计划中的授权规则；SessionModeGrantEffect 按计划和版本切换会话模式。审批核心不直接写规则或切模式。详细状态和等待语义见[独立审批说明](approval-plugin.md)。

## 通知事件

权限模块的通知事件分两层。进程内事件带统一外层，定义在共享契约 `crates/core/contracts/permission-contracts/src/events.rs`，权限、审批和 Agent Runtime 监听同一个 Rust 类型；对外 SSE 事件由发送插件把进程内事件的属性转换成 SDK 约定的字段得到，事件名不变。

| 进程内事件 | 发布方 | 何时发出 | 属性 |
|---|---|---|---|
| `permission-approval/request.will_ask` | 审批插件 | 审批请求创建之前 | 发起询问的主体、工作区、会话、调用 ID、工具名，以及当前的扩展数据。这是 waterfall，监听器修改扩展数据后交给下游 |
| `permission-approval/request.asked` | 审批插件 | 审批请求创建后 | 请求 ID（格式 `perm-<毫秒时间戳>-<随机数>`）、工具名、工具入参、匹配模式、“始终允许”规则、扩展数据，以及可选的调用 ID 和消息 ID |
| `permission-approval/request.timed_out` | 审批插件 | 请求等待回复到期时 | 请求 ID、到期原因、扩展数据 |
| `permission-approval/request.resolved` | 审批插件 | 请求第一次进入终态时 | 请求 ID、终态（approved / rejected / expired / cancelled）、用户的回复（到期和取消时没有）、扩展数据、记录版本号 |
| `permission-approval/request.effect_resolved` | 审批插件 | 用户选择“始终允许”后，长期授权有了结果 | 请求 ID、结果（applied / not_applied / outcome_unknown）、实际生效的回复（结果未知时没有）、原因、扩展数据、记录版本号 |
| `permission/session.mode_changed` | 权限插件 | 会话的权限模式切换后 | 切换后的模式、记录版本号 |
| `permission/rules.updated` | 权限插件 | 规则集每次提交后 | 按来源分组的允许、拒绝、询问规则，规则集版本号 |
| `working_directories.updated` | 权限插件 | 会话的额外工作目录增删成功后 | 更新后的完整目录列表（每项含路径和来源）、是否写入配置 |

- **外层与命名**：每个事件都用契约仓的统一外层 `EventEnvelope` 包装，可见性为 `public`，来源是发布插件。会话归属写在外层的 `session_id` 上，属性使用下划线命名，可选字段没有取值时不输出。事件类型自带可见性和来源常量，发布方通过类型上的 `envelope` 方法组装外层，不自行决定可见性；事件标识和时间由权限插件生成（`event_envelope` 模块），审批插件共用，契约里不读取进程信息。
- **对外事件**：`request.asked`、`request.timed_out` 转换成 `permission.asked`、`permission.timeout`；`request.resolved` 和 `request.effect_resolved` 都转换成 `permission.replied`；`session.mode_changed`、`rules.updated` 转换成 `permission.mode_changed`、`permission.rules_updated`。字段转换集中在发送插件的输出适配器里，宿主映射只确定会话路由。
- **子代理的询问路由**：子代理或团队成员发起询问时，Agent Runtime 在准备工具调用时把该代理的身份（`AgentIdentity`，含代理、主代理、父代理与主会话标识）写进 `CallContext.identity`（`core-contracts`）；工具运行时把它复制到 `ToolCallOrigin`，审批插件处理 `tool.execute.ask` 时读取并冻结进请求，发布 `permission-approval/request.asked` 时把外层的 `session_id` 直接写成身份里的主会话。对外的 `permission.asked` 因此落在根会话的事件流里，而不是子代理自己的会话；客户端在父会话里收到并渲染审批卡片。`permission.list` 的 `sessionID`、按 `sessionID` 过滤以及 `count_pending_permission_asks` 的计数都使用同一个归属会话，客户端刷新待审批列表时才能与事件对应。没有身份（根代理或未登记的调用）时保持原会话路由。身份只存在于进程内事件，序列化时被跳过，不进入对外载荷。
- **以 SDK 为准**：对外只输出 SDK 契约里声明的字段。回复事件的实际生效字段名是 `effective_reply`；用户选择“始终允许”时先收到一条不带它的 `permission.replied`，长期授权结果确定后再收到一条带它的。载荷里没有微秒时间戳，也不带 `permissionSuggestions` 和 `agent_*` 字段。
- **到期与取消**：请求到期时先发 `request.timed_out`，再发结果为到期的 `request.resolved`；对外对应 `permission.timeout` 和 `permission.replied(reject)`。被取消的请求（会话中止、级联拒绝）发结果为取消的 `request.resolved`。两者由审批插件在提交审批事实的同一个发布点先后发出（`publish_permission_events.rs` 负责转换）。
- **扩展数据 `extras`**：标准权限事件只描述权限本身；子代理等场景需要随事件带出的其他业务信息放在 `extras` 里，键和值由放入它的插件约定，审批插件不解释、不修改，只负责原样传输。数据由其他插件通过 `permission-approval/request.will_ask` waterfall 补充：审批插件在创建请求之前派发它，用最终返回的 `extras` 冻结进请求，后续 `asked`、`timed_out`、`resolved`、`effect_resolved` 都带同一份。没有监听器时 `extras` 为空，序列化时省略。重试命中已有请求时沿用第一次的 `extras`，它不参与幂等比较。对外 SDK 事件的五个权限事件（`permission.asked`、`permission.replied`、`permission.timeout`、`permission.mode_changed`、`permission.rules_updated`）都带可选的 `extras` 字段，输出适配器原样搬运，为空时不输出；SDK 类型里的字段由契约仓 `core-wire` 定义。
- **Agent Runtime 的消费**：Agent Runtime 监听 `permission-approval/request.asked` 和 `permission-approval/request.resolved`。前者发布 `agent-runtime/agent.asked` 与 `agent-runtime/agent.status_changed(requires_action)`；后者在查询到该会话待审批数量归零时发布 `agent-runtime/agent.replied` 与 `agent-runtime/agent.status_changed(running)`。授权结果事件不改变待审批数量，Agent Runtime 不订阅。
- **模式切换**：`session.mode_changed` 由权限插件在会话模式变化后发出。会话还没有权限记录时，第一次设置模式仍然只是建立记录（版本号从 0 开始）；如果会话此前被明确指定过模式（保存在会话元数据，或创建会话时指定），而这次设置的模式与它不同，建立记录后会发出事件。创建会话时的权限模式随 `session/created` 的请求参数（`permission_mode`，与接口契约的字段名一致）转交，权限插件监听这个事件并把它记为该会话的初始模式。`-p --permission-mode` 和 HTTP `session.create` 的 `permission_mode` 走同一条路径；早期接口和命令行使用的小驼峰键名 `permissionMode` 仍然识别，但不再使用；已经保存过的模式不会被它覆盖。
- **规则变更**：`rules.updated` 由规则存储在提交变更后发出；内置规则不在分组里单独区分，按来源 `builtin` 分组。
- **没有会话的事件**：没有会话归属的请求没有路由范围，不会推送给客户端。通过规则接口按目录增删的是工作区级规则，它的 `rules.updated` 事件没有会话：宿主把这个事件发给该工作区下当前已绑定的每个会话，各带自己的会话标识；工作区下还没有会话时不发。进程内仍然只有一条不带会话的事件。
- **额外工作目录**：`working_directories.updated` 由权限插件在额外工作目录的增删接口成功后发出，定义与权限事件放在同一个共享契约文件，同样带统一外层，会话归属写在外层的 `session_id` 上。它给出更新后的完整列表（每项含路径和来源），请求带了持久化标记时 `persist` 为真；操作失败（例如删除不存在的目录）或只是查询时不发事件。这个事件总是属于某个会话。对外 SSE 事件的名称不变，会话标识仍写在载荷的 `sessionID` 里；时间戳只出现在事件外层，载荷里不再带 `timestamp`。
- **历史记录**：事件日志里升级前写入的权限记录已经是 SDK 格式，输出适配器按原格式输出，不做转换。
- SDK 里另有 `permission.requested`，按约定不实现。

## 动态模式与策略

| 后续要开发什么 | 修改或实现什么 | 接入方式 |
|---|---|---|
| 一种具体 permission mode | 实现 PermissionMode 的 descriptor、is_available、evaluate、on_enter、on_exit | 在提供方 apply 中调用 provide_mode，再为会话选择该模式。 |
| 一条现有算法的 permission rules | 构造 RuleSpec 数据 | 调用 RuleManagementService.update_permission_rules。 |
| 一种新规则匹配算法 | 实现 RuleMatcher 的 descriptor、compile、evaluate | 调用 provide_matcher，由规则通过 matcher_id 引用。 |
| 一种额外检查 | 实现 PermissionPolicy | 调用 provide_policy，判断主流程按统一接口消费。 |
| 一种 Always 授权动作 | 实现 ApprovalEffectHandler 的 descriptor、validate、apply | 调用 provide_effect，创建询问时提供对应计划。 |
| 一种审批存储后端 | 实现 ApprovalStoreFactory、ApprovalStore 和观察语义 | 通过 ApprovalConfig.store_factory 注入，必须保留原子性和重试语义。 |

扩展声明使用 Cordis 提供的接口。插件加载、替换、卸载、在途调用和资源清理由 Cordis 管理，业务不另建注册控制或任务管理器。

## 完整文件清单

下面覆盖本批代码、测试、依赖与导读的 70 个计划文件。每个文件都链接到实际位置。详细设计和验收规格另见[审查总览](../openspec/changes/permission-framework-p1/review-overview.md)。

### 权限判断实现

| 文件 | 作用 |
|---|---|
| [permission_evaluate/mod.rs](../crates/core/plugins/agent-permissions-and-security/permission/src/permission_evaluate/mod.rs) | 权限框架入口 |
| [permission_evaluate/config.rs](../crates/core/plugins/agent-permissions-and-security/permission/src/permission_evaluate/config.rs) | 配置哪些可选检查项必须存在；默认空列表。真实事件接入后才会在插件中传给判断对象。 |
| [permission_evaluate/get_permission_check_rules.rs](../crates/core/plugins/agent-permissions-and-security/permission/src/permission_evaluate/get_permission_check_rules.rs) | 取得这次要执行的可选检查项，检查必需项是否缺失，再固定它们本次使用的数据；不做判断。 |
| [permission_evaluate/evaluate_permission.rs](../crates/core/plugins/agent-permissions-and-security/permission/src/permission_evaluate/evaluate_permission.rs) | 权限检查主流程：读会话模式、调用模式和可选检查项、合并意见，返回 Allow / Deny / Ask 或检查错误。 |
| [permission_evaluate/session_permission_mode.rs](../crates/core/plugins/agent-permissions-and-security/permission/src/permission_evaluate/session_permission_mode.rs) | 保存每个会话当前使用的模式、模式状态和版本；提供创建、查询、切换、清理及切换回执。 |

### 权限规则实现

| 文件 | 作用 |
|---|---|
| [permission_rules/mod.rs](../crates/core/plugins/agent-permissions-and-security/permission/src/permission_rules/mod.rs) | 可选规则入口 |
| [permission_rules/evaluate_permission_rules.rs](../crates/core/plugins/agent-permissions-and-security/permission/src/permission_rules/evaluate_permission_rules.rs) | 将具体规则实现接到 PermissionPolicy 接口，让判断主流程能够按统一方式调用规则。 |
| [permission_rules/manage_permission_rules.rs](../crates/core/plugins/agent-permissions-and-security/permission/src/permission_rules/manage_permission_rules.rs) | 查询、批量新增/修改/删除、重新加载、编译并发布整套规则；包含默认内存后端及授权回执去重。 |
| [permission_rules/match_permission_rules.rs](../crates/core/plugins/agent-permissions-and-security/permission/src/permission_rules/match_permission_rules.rs) | 实现工具名等值、JSON 顶层字段等值两个参考算法；其他算法通过注入的接口获取。 |

### 创建询问与审批实现

| 文件 | 作用 |
|---|---|
| [permission_approval/mod.rs](../crates/core/plugins/agent-permissions-and-security/permission-approval/src/permission_approval/mod.rs) | 通用审批实现入口 |
| [permission_approval/config.rs](../crates/core/plugins/agent-permissions-and-security/permission-approval/src/permission_approval/config.rs) | 请求和等待者限额、超时、保留期、效果并发等配置；提供默认时钟、随机 ID 及依赖注入位置。 |
| [permission_approval/process_permission_approval.rs](../crates/core/plugins/agent-permissions-and-security/permission-approval/src/permission_approval/process_permission_approval.rs) | 实现公开审批操作：委托创建询问，处理查询、回复、等待和取消；组织存储提交与状态通知。 |
| [permission_approval/create_permission_ask.rs](../crates/core/plugins/agent-permissions-and-security/permission-approval/src/permission_approval/create_permission_ask.rs) | 创建询问请求的内部实现：校验访问范围和输入、识别重试、校验 Always 计划、生成 ID、原子保存。 |
| [permission_approval/state.rs](../crates/core/plugins/agent-permissions-and-security/permission-approval/src/permission_approval/state.rs) | 纯状态机：规定 Once / Always / Reject / Cancel / Expire 如何改变请求状态；不读写存储。 |
| [permission_approval/store.rs](../crates/core/plugins/agent-permissions-and-security/permission-approval/src/permission_approval/store.rs) | 默认内存存储工厂；通过 ApprovalStoreFactory 接口保留替换后端的入口。 |
| [permission_approval/store/memory.rs](../crates/core/plugins/agent-permissions-and-security/permission-approval/src/permission_approval/store/memory.rs) | 内存状态核心：同一事务内判重和修改；管理请求、回复回执、等待者、授权效果、限额和保留回收。 |
| [permission_approval/deadline.rs](../crates/core/plugins/agent-permissions-and-security/permission-approval/src/permission_approval/deadline.rs) | 只判断请求或未开始的授权效果是否到期；实际状态修改和回收在存储中。 |
| [permission_approval/effects.rs](../crates/core/plugins/agent-permissions-and-security/permission-approval/src/permission_approval/effects.rs) | 领取已接受的 Always 效果，查找并调用处理器，保存真实结果；不执行原工具操作。 |
| [permission_approval/check_permission_approval_plan.rs](../crates/core/plugins/agent-permissions-and-security/permission-approval/src/permission_approval/check_permission_approval_plan.rs) | 检查授权计划的 handler_id、plan_schema 是否与当前处理器一致；不修改或执行计划。 |

### Always 授权动作

| 文件 | 作用 |
|---|---|
| [permission_approval_effects/mod.rs](../crates/core/plugins/agent-permissions-and-security/permission-approval/src/permission_approval_effects/mod.rs) | 导出两个可选授权桥接，并检查计划中的会话范围、版本等共同字段。 |
| [permission_approval_effects/mode_grant.rs](../crates/core/plugins/agent-permissions-and-security/permission-approval/src/permission_approval_effects/mode_grant.rs) | SessionModeGrantEffect：按计划和会话版本切换模式，冲突时不覆盖用户的新选择。 |

### 插件装配和对外导出

| 文件 | 作用 |
|---|---|
| [Cargo.toml](../crates/core/plugins/agent-permissions-and-security/permission/Cargo.toml) | 权限插件的依赖：Cordis 插件 SDK、命令语法分析、配置和会话等契约。 |
| [src/lib.rs](../crates/core/plugins/agent-permissions-and-security/permission/src/lib.rs) | 权限插件 crate 的导出：协议、权限判断、会话权限模式和插件入口。 |
| [src/plugin.rs](../crates/core/plugins/agent-permissions-and-security/permission/src/plugin.rs) | 插件入口和工厂：按仓库约定提供 `Factory`，并导出权限插件的 Cordis 适配。 |
| [src/plugin/permission_evaluate.rs](../crates/core/plugins/agent-permissions-and-security/permission/src/plugin/permission_evaluate.rs) | 权限插件装配入口：创建会话权限状态并发布服务；真实事件监听保留中文 TODO，当前不组装外部请求链路。 |
| [src/plugin/permission_approval.rs](../crates/core/plugins/agent-permissions-and-security/permission-approval/src/plugin/permission_approval.rs) | 审批插件装配入口：创建存储和审批处理对象，发布服务，声明定时维护、长期授权回调及关闭回调。 |

### 协议部分：两个插件各自的 `src/contracts` 模块

| 文件 | 作用 |
|---|---|
| [lib.rs](../crates/core/plugins/agent-permissions-and-security/permission/src/contracts/mod.rs) | 导出权限、规则、Ask 公共模块 |
| [permission/mod.rs](../crates/core/plugins/agent-permissions-and-security/permission/src/contracts/permission/mod.rs) | 权限领域入口 |
| [permission/model.rs](../crates/core/plugins/agent-permissions-and-security/permission/src/contracts/permission/model.rs) | 内部调用资料 FrozenToolCall、scope、判断意见、三态结果和错误；真实事件字段映射标有 TODO。 |
| [permission/permission_mode.rs](../crates/core/plugins/agent-permissions-and-security/permission/src/contracts/permission/permission_mode.rs) | PermissionMode 接口、模式标识/状态格式和 GetPermissionMode 查询接口；具体模式算法尚未填入。 |
| [permission/policy.rs](../crates/core/plugins/agent-permissions-and-security/permission/src/contracts/permission/policy.rs) | PermissionPolicy / GetPermissionCheckRules：定义可选检查项及查询数据的接口。 |
| [permission/session_permission_mode.rs](../crates/core/plugins/agent-permissions-and-security/permission/src/contracts/permission/session_permission_mode.rs) | ManageSessionPermissionMode 接口，以及会话模式状态、版本和切换回执的数据类型。 |
| [permission_rules/mod.rs](../crates/core/plugins/agent-permissions-and-security/permission/src/contracts/permission_rules/mod.rs) | 规则独立领域入口 |
| [permission_rules/model.rs](../crates/core/plugins/agent-permissions-and-security/permission/src/contracts/permission_rules/model.rs) | 规则数据、批量变更、编译结果、整套规则版本和授权写入回执。 |
| [permission_rules/ports.rs](../crates/core/plugins/agent-permissions-and-security/permission/src/contracts/permission_rules/ports.rs) | 规则管理、可替换存储、规则匹配及匹配器查询接口。 |
| [permission_approval/mod.rs](../crates/core/plugins/agent-permissions-and-security/permission-approval/src/contracts/permission_approval/mod.rs) | 通用审批领域入口 |
| [permission_approval/model.rs](../crates/core/plugins/agent-permissions-and-security/permission-approval/src/contracts/permission_approval/model.rs) | 创建询问的入参、请求所属的范围、操作关联、展示内容、请求状态、用户回复和回执。 |
| [permission_approval/ports.rs](../crates/core/plugins/agent-permissions-and-security/permission-approval/src/contracts/permission_approval/ports.rs) | ManagePermissionApproval、存储/观察接口、时钟、ID 源与通知出口。 |
| [permission_approval/effects.rs](../crates/core/plugins/agent-permissions-and-security/permission-approval/src/contracts/permission_approval/effects.rs) | Always 计划、实际授权结果、ApprovalEffectHandler 及处理器查询接口。 |

### Cordis 服务适配：两个插件的 `src/contracts/services` 模块

| 文件 | 作用 |
|---|---|
| [lib.rs](../crates/core/plugins/agent-permissions-and-security/permission/src/contracts/mod.rs) | 导出权限、规则、Ask 的领域模块和 Cordis 服务 |
| [permission/mod.rs](../crates/core/plugins/agent-permissions-and-security/permission/src/contracts/services/permission/mod.rs) | 权限 Service 入口 |
| [permission/events.rs](../crates/core/plugins/agent-permissions-and-security/permission/src/contracts/services/permission/events.rs) | 原路径转发：通知事件已移到共享契约 `permission-contracts`，权限、审批和 Agent Runtime 监听同一个 Rust 类型。 |
| [permission-contracts/events.rs](../crates/core/contracts/permission-contracts/src/events.rs) | 五个权限通知事件的属性、事件类型和微秒时间戳。 |
| [permission-contracts/pending_asks.rs](../crates/core/contracts/permission-contracts/src/pending_asks.rs) | `CountPendingPermissionAsks` 端口与 `PendingPermissionAsksService` 服务槽；审批插件实现并发布，Agent Runtime 查询。 |
| [permission/extensions.rs](../crates/core/plugins/agent-permissions-and-security/permission/src/contracts/services/permission/extensions.rs) | 模式/策略服务声明与 Cordis 接入 |
| [permission/get_permission_mode.rs](../crates/core/plugins/agent-permissions-and-security/permission/src/contracts/services/permission/get_permission_mode.rs) | 通过 Cordis 查找可用权限模式，并把模式调用交给 Cordis 的服务引用处理。 |
| [permission/get_permission_check_rules.rs](../crates/core/plugins/agent-permissions-and-security/permission/src/contracts/services/permission/get_permission_check_rules.rs) | 通过 Cordis 查询当前已接入的可选检查项；不读取某个会话的具体规则数据。 |
| [permission/get_permission_rule_matcher.rs](../crates/core/plugins/agent-permissions-and-security/permission/src/contracts/services/permission/get_permission_rule_matcher.rs) | 通过 Cordis 按 matcher_id 查找规则匹配算法。 |
| [permission/check_permission_extension_id.rs](../crates/core/plugins/agent-permissions-and-security/permission/src/contracts/services/permission/check_permission_extension_id.rs) | 拒绝空的或重复的业务 ID，避免无法确定该选择哪个实现；不管理插件生命周期。 |
| [permission/session_permission_mode.rs](../crates/core/plugins/agent-permissions-and-security/permission/src/contracts/services/permission/session_permission_mode.rs) | SessionPermissionModeService：对外转发会话权限模式操作，内部使用同一个状态管理对象。 |
| [permission_rules.rs](../crates/core/plugins/agent-permissions-and-security/permission/src/contracts/services/permission_rules.rs) | RuleManagementService：对外提供规则查询、更新、重新加载和授权写入；带会话 ID 的作用域对应只保存在内存里的会话规则。 |
| [permission_approval/mod.rs](../crates/core/plugins/agent-permissions-and-security/permission-approval/src/contracts/services/permission_approval/mod.rs) | 审批服务入口 |
| [permission_approval/service.rs](../crates/core/plugins/agent-permissions-and-security/permission-approval/src/contracts/services/permission_approval/service.rs) | PermissionApprovalService：外部创建询问、回复、查询、等待和取消的实际服务入口。 |
| [permission_approval/get_permission_approval_handler.rs](../crates/core/plugins/agent-permissions-and-security/permission-approval/src/contracts/services/permission_approval/get_permission_approval_handler.rs) | 声明 Always 处理器贡献，并通过 Cordis 按 handler_id 查找处理器。 |
| [permission_approval/events.rs](../crates/core/plugins/agent-permissions-and-security/permission-approval/src/contracts/services/permission_approval/mod.rs) | 请求已创建、决定已结束、授权效果已结束三类通知；通知不代替存储中的审批事实。 |

### 测试与测试辅助

| 文件 | 作用 |
|---|---|
| [tests/plugin.rs](../crates/core/plugins/agent-permissions-and-security/permission/tests/plugin.rs) | 插件集成测试入口；挂入新插件测试，同时保留既有 Gateway 回归。 |
| [tests/plugin/permission_evaluate.rs](../crates/core/plugins/agent-permissions-and-security/permission/tests/plugin/permission_evaluate.rs) | 验证会话服务独立挂载、内部判断，以及插件不会误接管候选事件。 |
| [tests/plugin/permission_approval.rs](../crates/core/plugins/agent-permissions-and-security/permission-approval/tests/plugin/permission_approval.rs) | 验证审批独立挂载、空内存重建和关闭时处理 Pending 请求。 |
| [tests/permission_evaluate.rs](../crates/core/plugins/agent-permissions-and-security/permission-approval/tests/permission_evaluate.rs) | 验证无规则判断、可选检查组合、16 种意见合并、只返回 Ask 和必需检查项缺失。 |
| [tests/permission_mode.rs](../crates/core/plugins/agent-permissions-and-security/permission/tests/permission_mode.rs) | 用测试模式验证动态接入、会话选择、版本冲突和模式状态格式兼容；不是六种模式的产品算法。 |
| [tests/permission_rules.rs](../crates/core/plugins/agent-permissions-and-security/permission/tests/permission_rules.rs) | 验证规则增删改、整批提交、失败保留旧版本、固定规则数据和匹配算法扩展。 |
| [tests/permission_approval_requests.rs](../crates/core/plugins/agent-permissions-and-security/permission-approval/tests/permission_approval_requests.rs) | 验证创建、身份范围、回复重试、状态竞争、等待、取消、到期、限额及回收。 |
| [tests/permission_approval_effects.rs](../crates/core/plugins/agent-permissions-and-security/permission-approval/tests/permission_approval_effects.rs) | 验证 Always 生效/未生效/未知、断线、处理期限和两种真实授权桥接。 |
| [tests/support/mod.rs](../crates/core/plugins/agent-permissions-and-security/permission/tests/support/mod.rs) | 本批测试支持模块入口 |
| [tests/support/permission_evaluate.rs](../crates/core/plugins/agent-permissions-and-security/permission-approval/tests/support/permission_evaluate.rs) | 测试模式、检查项及内部判断对象的组装示例；使用真实会话服务，不模拟已完成的上游接入。 |
| [tests/support/permission_approval.rs](../crates/core/plugins/agent-permissions-and-security/permission-approval/tests/support/permission_approval.rs) | 可控时钟、ID、长期授权结果和故障注入等测试辅助。 |

### 依赖和文档导航

| 文件 | 作用 |
|---|---|
| [Cargo.lock](../Cargo.lock) | 锁定依赖版本和关系。 |
| [docs/permission-framework.md](../docs/permission-framework.md) | 本阅读指引：入口、阅读路线、调用流程和完整文件职责清单。 |
| [docs/approval-plugin.md](../docs/approval-plugin.md) | 审批状态、Always 实际效果、等待和存储语义的补充说明。 |
| [docs/README.md](../docs/README.md) | 文档导航入口。 |

## 操作命名

权限模式是 permission mode；权限规则是 permission rules；权限判断是 permission evaluate；创建询问是 permission ask；权限审批是 permission approval。操作名称采用“动词 + 业务名词”，例如 evaluate_permission、get_permission_check_rules、merge_permission_results、create_permission_ask、reply_permission_approval。

## 上游权限事件待接入

这些是明确保留的中文 TODO，不作为已经对接完成的能力：

| 代码中的 TODO 标识 | 待明确的内容 |
|---|---|
| 权限事件接入 | 真实事件类型、名称、输入输出，以及监听注册。 |
| 权限请求映射 | sessionId、主体/工作区、调用 ID、工具名和版本的来源与字段类型。 |
| 权限会话初始化 | 首个请求前由谁创建会话权限状态、初始模式来源、清理时机。 |
| 权限输入解析 | 参数是字符串还是结构化值，嵌套字段和命令/路径如何提取。 |
| 权限返回映射 | 三态、错误、Ask 展示资料如何包装返回，是否继续 next。 |
| 权限事件生命周期 | 路由、监听范围、超时、取消。 |
| 权限审批衔接 | 外部如何创建询问、确定请求所属的范围、关联原操作并提供 Always 计划。 |
| 权限接入验收 | 使用真实上游契约验证字段映射、返回、错误及取消行为。 |

候选事件位于 [permission/events.rs](../crates/core/plugins/agent-permissions-and-security/permission/src/contracts/services/permission/events.rs)，监听占位位于 [plugin/permission_evaluate.rs](../crates/core/plugins/agent-permissions-and-security/permission/src/plugin/permission_evaluate.rs)。测试只证明内部业务逻辑和独立服务可用，不证明真实上游事件已接通。

## 修改范围和保留内容

本批新增权限判断、会话模式管理、可选规则、独立询问/审批、Always 授权动作及其契约、服务和测试。近期命名调整把职责写入文件和操作名，并将服务查询拆开、创建询问单独实现；业务判断和状态语义保持原设计。

工具侧新增接入和联合测试已撤回。原有 Gateway、持久审批/Turn 恢复链及 Factory/Activation 保留原行为，当前两个插件需要组合根显式挂载。旧的 approval/、gateway/、plugin/approval/ 和 plugin/gateway/ 可在审查既有链路时另读，不是本批新流程的入口。

规则、会话模式状态和默认审批存储当前都在内存中。没有交付六种具体模式算法、完整命令/路径解析、跨重启审批恢复、产品 UI/HTTP 或生产工具链路迁移。验证和待办以[任务记录](../openspec/changes/permission-framework-p1/tasks.md)为准。
